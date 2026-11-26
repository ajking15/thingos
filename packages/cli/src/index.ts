#!/usr/bin/env bun
import { existsSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildCtapp } from "./build.ts";
import { daemonBaseUrl, listInstalledApps, pushCtapp, uninstallApp } from "./push.ts";

function printHelp(): void {
  console.log(`ThingOS .ctapp CLI

Usage:
  ctapp build <app-dir> [--out <file.ctapp>] [--no-minify]
  ctapp build-all [--dir <apps-dir>] [--out-dir <dist>] [--no-minify]
  ctapp push <file.ctapp | app-dir> [--host <host[:port]>] [--token <token>] [--no-minify]
  ctapp list [--host <host[:port]>]
  ctapp uninstall <app-uuid> [--host <host[:port]>] [--token <token>]
  ctapp cast <youtube-or-video-url> [--host <host[:port]>] [--title <title>] [--queue] [--muted]
  ctapp cast-stop [--host <host[:port]>]

Environment:
  SUPERBIRD_HOST           Target daemon host/URL (default: 127.0.0.1:8891)
  SUPERBIRD_ADMIN_TOKEN    Admin token for push/uninstall (shown once on the phone after
                           device setup; read from ./data/admin-token for a local daemon)`);
}

function getFlag(args: string[], name: string): string | undefined {
  const idx = args.indexOf(name);
  if (idx !== -1 && idx + 1 < args.length) {
    return args[idx + 1];
  }
  return undefined;
}

function hasFlag(args: string[], name: string): boolean {
  return args.includes(name);
}

function positional(args: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (
      a === "--out" ||
      a === "--out-dir" ||
      a === "--dir" ||
      a === "--host" ||
      a === "--token" ||
      a === "--title"
    ) {
      i++;
      continue;
    }
    if (a.startsWith("-")) continue;
    out.push(a);
  }
  return out;
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const cmd = args[0];

  if (!cmd || cmd === "-h" || cmd === "--help" || cmd === "help") {
    printHelp();
    return;
  }

  const rest = args.slice(1);
  const pos = positional(rest);
  const minify = !hasFlag(rest, "--no-minify");

  switch (cmd) {
    case "build": {
      const appDir = pos[0] ?? ".";
      const outFile = getFlag(rest, "--out");
      const res = await buildCtapp({ appDir, outFile, minify });
      console.log(
        `Built ${res.manifest.name} v${res.manifest.version} -> ${res.outFile}\n` +
          `  id:     ${res.manifest.id}\n` +
          `  size:   ${res.bytes} bytes (${res.files.length} files)\n` +
          `  sha256: ${res.sha256}`
      );
      break;
    }

    case "build-all": {
      const appsDir = resolve(getFlag(rest, "--dir") ?? "packages/apps");
      const outDir = resolve(getFlag(rest, "--out-dir") ?? "dist");
      if (!existsSync(appsDir)) {
        throw new Error(`Apps directory not found: ${appsDir}`);
      }
      const dirs = readdirSync(appsDir, { withFileTypes: true })
        .filter((d) => d.isDirectory() && existsSync(join(appsDir, d.name, "manifest.json")))
        .map((d) => d.name)
        .sort();
      if (dirs.length === 0) {
        console.log(`No apps found under ${appsDir}`);
        return;
      }
      for (const name of dirs) {
        const res = await buildCtapp({
          appDir: join(appsDir, name),
          outFile: join(outDir, `${name}.ctapp`),
          minify,
        });
        console.log(
          `Built ${res.manifest.name} v${res.manifest.version} (${res.bytes} B) -> ${res.outFile}`
        );
      }
      break;
    }

    case "push": {
      const target = pos[0];
      if (!target) {
        throw new Error("Usage: ctapp push <file.ctapp | app-dir> [--host <host>]");
      }
      const host = getFlag(rest, "--host");
      const token = getFlag(rest, "--token");
      const res = await pushCtapp({ target, host, token, minify });
      const verb = res.replaced ? "Updated" : "Installed";
      console.log(
        `${verb} ${res.app.name} v${res.app.version} on ${daemonBaseUrl(host)}\n` +
          `  id:                ${res.app.id}\n` +
          `  sha256:            ${res.sha256}\n` +
          `  files:             ${res.files} (${res.unpacked_bytes} bytes unpacked)\n` +
          `  widgets_refreshed: ${res.widgets_refreshed}\n` +
          `  app_restarted:     ${res.app_restarted}`
      );
      break;
    }

    case "list": {
      const host = getFlag(rest, "--host");
      const apps = await listInstalledApps(host);
      if (apps.length === 0) {
        console.log(`No apps installed on ${daemonBaseUrl(host)}`);
        return;
      }
      for (const app of apps) {
        const w = app.widgets?.length ?? 0;
        console.log(`${app.id}  ${app.name} v${app.version}  (${w} widget${w === 1 ? "" : "s"})`);
      }
      break;
    }

    case "uninstall": {
      const appId = pos[0];
      if (!appId) {
        throw new Error("Usage: ctapp uninstall <app-uuid> [--host <host>]");
      }
      const host = getFlag(rest, "--host");
      const token = getFlag(rest, "--token");
      await uninstallApp(appId, host, token);
      console.log(`Uninstalled ${appId} from ${daemonBaseUrl(host)}`);
      break;
    }

    case "cast": {
      const url = pos[0];
      if (!url) {
        throw new Error("Usage: ctapp cast <youtube-or-video-url> [--host <host>] [--queue] [--muted]");
      }
      const host = getFlag(rest, "--host");
      const title = getFlag(rest, "--title");
      const enqueue = hasFlag(rest, "--queue");
      const muted = hasFlag(rest, "--muted") ? true : undefined;
      const baseUrl = daemonBaseUrl(host);
      const res = await fetch(`${baseUrl}/api/cast/play`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ url, title, enqueue, muted }),
      });
      const data = (await res.json()) as { active?: { title: string }; error?: string };
      if (!res.ok) {
        throw new Error(`Cast failed (HTTP ${res.status}): ${data.error ?? res.statusText}`);
      }
      console.log(
        enqueue
          ? `Queued on ${baseUrl}`
          : `Casting "${data.active?.title ?? url}" on ${baseUrl}`
      );
      break;
    }

    case "cast-stop": {
      const host = getFlag(rest, "--host");
      const baseUrl = daemonBaseUrl(host);
      const res = await fetch(`${baseUrl}/api/cast/control`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ action: "stop" }),
      });
      if (!res.ok) {
        throw new Error(`Stop cast failed (HTTP ${res.status})`);
      }
      console.log(`Stopped casting on ${baseUrl}`);
      break;
    }

    default:
      throw new Error(`Unknown command '${cmd}'. Run 'ctapp --help' for usage.`);
  }
}

main().catch((err) => {
  console.error(`Error: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
});
