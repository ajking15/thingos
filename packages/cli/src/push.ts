import { existsSync, mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { buildCtapp } from "./build.ts";
import type { AppManifest } from "./manifest.ts";

export interface PushOptions {
  target: string;
  host?: string;
  token?: string;
  minify?: boolean;
}

export interface InstallResponse {
  app: AppManifest;
  sha256: string;
  files: number;
  unpacked_bytes: number;
  replaced: boolean;
  widgets_refreshed: number;
  app_restarted: boolean;
}

export function daemonBaseUrl(host?: string): string {
  const raw = host || process.env.SUPERBIRD_HOST || "127.0.0.1:8891";
  if (raw.startsWith("http://") || raw.startsWith("https://")) {
    return raw.replace(/\/+$/, "");
  }
  return raw.includes(":") ? `http://${raw}` : `http://${raw}:8891`;
}

export async function pushCtapp(options: PushOptions): Promise<InstallResponse> {
  const targetPath = resolve(options.target);
  if (!existsSync(targetPath)) {
    throw new Error(`Target not found: ${targetPath}`);
  }

  let ctappPath = targetPath;
  let tempDir: string | undefined;

  if (statSync(targetPath).isDirectory()) {
    tempDir = mkdtempSync(join(tmpdir(), "ctapp-push-"));
    const built = await buildCtapp({
      appDir: targetPath,
      outFile: join(tempDir, "bundle.ctapp"),
      minify: options.minify,
    });
    ctappPath = built.outFile;
  }

  try {
    const bytes = new Uint8Array(await Bun.file(ctappPath).arrayBuffer());
    const sha256 = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    const baseUrl = daemonBaseUrl(options.host);
    const token = options.token || process.env.SUPERBIRD_INSTALL_TOKEN;

    const headers: Record<string, string> = {
      "content-type": "application/octet-stream",
      "x-ctapp-sha256": sha256,
    };
    if (token) {
      headers["authorization"] = `Bearer ${token}`;
    }

    const res = await fetch(`${baseUrl}/api/apps/install`, {
      method: "POST",
      headers,
      body: bytes,
    });

    const text = await res.text();
    let body: unknown;
    try {
      body = JSON.parse(text);
    } catch {
      body = text;
    }

    if (!res.ok) {
      const msg =
        typeof body === "object" && body && "error" in body
          ? String((body as { error: unknown }).error)
          : text;
      throw new Error(`Install failed (HTTP ${res.status}): ${msg}`);
    }

    return body as InstallResponse;
  } finally {
    if (tempDir) {
      rmSync(tempDir, { recursive: true, force: true });
    }
  }
}

export async function listInstalledApps(host?: string): Promise<AppManifest[]> {
  const baseUrl = daemonBaseUrl(host);
  const res = await fetch(`${baseUrl}/api/apps`);
  if (!res.ok) {
    throw new Error(`GET /api/apps failed (HTTP ${res.status}): ${await res.text()}`);
  }
  const data = (await res.json()) as { apps: AppManifest[] };
  return data.apps;
}

export async function uninstallApp(appId: string, host?: string, token?: string): Promise<void> {
  const baseUrl = daemonBaseUrl(host);
  const auth = token || process.env.SUPERBIRD_INSTALL_TOKEN;
  const headers: Record<string, string> = {};
  if (auth) {
    headers["authorization"] = `Bearer ${auth}`;
  }
  const res = await fetch(`${baseUrl}/api/apps/${encodeURIComponent(appId)}`, {
    method: "DELETE",
    headers,
  });
  if (!res.ok) {
    throw new Error(`DELETE /api/apps/${appId} failed (HTTP ${res.status}): ${await res.text()}`);
  }
}
