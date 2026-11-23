import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { type AppManifest, validateManifest } from "./manifest.ts";
import { createZip, normalizeZipPath, type ZipEntryInput } from "./zip.ts";

export interface BuildOptions {
  appDir: string;
  outFile?: string;
  minify?: boolean;
}

export interface BuildResult {
  manifest: AppManifest;
  outFile: string;
  sha256: string;
  bytes: number;
  files: string[];
}

function slugify(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "") || "app";
}

function walkFiles(dir: string, base = dir): string[] {
  const out: string[] = [];
  if (!existsSync(dir)) return out;
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    const st = statSync(full);
    if (st.isDirectory()) {
      out.push(...walkFiles(full, base));
    } else if (st.isFile()) {
      out.push(relative(base, full));
    }
  }
  return out;
}

export async function buildCtapp(options: BuildOptions): Promise<BuildResult> {
  const appDir = resolve(options.appDir);
  const manifestPath = join(appDir, "manifest.json");
  if (!existsSync(manifestPath)) {
    throw new Error(`manifest.json not found in ${appDir}`);
  }

  const rawManifest = await Bun.file(manifestPath).text();
  const manifest = validateManifest(JSON.parse(rawManifest));
  const minify = options.minify ?? true;

  const entries = new Map<string, Uint8Array>();
  entries.set("manifest.json", new TextEncoder().encode(JSON.stringify(manifest, null, 2) + "\n"));

  // 1. Bundle web app entry (if declared).
  if (manifest.app) {
    const entryRel = normalizeZipPath(manifest.app.entry);
    const entryAbs = join(appDir, entryRel);
    if (!existsSync(entryAbs)) {
      throw new Error(`App entry '${entryRel}' does not exist in ${appDir}`);
    }

    const tmpOut = mkdtempSync(join(tmpdir(), "ctapp-app-"));
    try {
      const built = await Bun.build({
        entrypoints: [entryAbs],
        outdir: tmpOut,
        target: "browser",
        minify,
      });
      if (!built.success) {
        const msgs = built.logs.map((l) => l.message).join("\n");
        throw new Error(`Failed to bundle app entry '${entryRel}':\n${msgs}`);
      }

      const entryDir = dirname(entryRel);
      const entryBase = basename(entryRel);
      for (const relOut of walkFiles(tmpOut)) {
        const data = new Uint8Array(await Bun.file(join(tmpOut, relOut)).arrayBuffer());
        // Place output alongside the declared entry path inside the archive.
        const archivePath =
          entryDir === "." ? normalizeZipPath(relOut) : normalizeZipPath(join(entryDir, relOut));
        entries.set(archivePath, data);
      }

      // Ensure the declared entry path is present in the archive.
      if (!entries.has(entryRel)) {
        const fallback = normalizeZipPath(entryDir === "." ? entryBase : join(entryDir, entryBase));
        if (!entries.has(fallback)) {
          throw new Error(`Bundled app did not produce expected entry '${entryRel}'`);
        }
      }
    } finally {
      rmSync(tmpOut, { recursive: true, force: true });
    }
  }

  // 2. Bundle each QuickJS widget as a self-contained classic IIFE script.
  for (const widget of manifest.widgets ?? []) {
    const entryRel = normalizeZipPath(widget.entry);
    const entryAbs = join(appDir, entryRel);
    if (!existsSync(entryAbs)) {
      throw new Error(`Widget '${widget.id}' entry '${entryRel}' does not exist in ${appDir}`);
    }

    const built = await Bun.build({
      entrypoints: [entryAbs],
      format: "iife",
      target: "browser",
      minify,
    });
    if (!built.success || built.outputs.length === 0) {
      const msgs = built.logs.map((l) => l.message).join("\n");
      throw new Error(`Failed to bundle widget '${widget.id}' (${entryRel}):\n${msgs}`);
    }
    const bytes = new Uint8Array(await built.outputs[0]!.arrayBuffer());
    entries.set(entryRel, bytes);
  }

  // 3. Copy icon and static `assets/` files if present.
  const iconRel = normalizeZipPath(manifest.icon);
  const iconAbs = join(appDir, iconRel);
  if (existsSync(iconAbs) && !entries.has(iconRel)) {
    entries.set(iconRel, new Uint8Array(await Bun.file(iconAbs).arrayBuffer()));
  }
  const assetsDir = join(appDir, "assets");
  if (existsSync(assetsDir)) {
    for (const rel of walkFiles(assetsDir)) {
      const archivePath = normalizeZipPath(join("assets", rel));
      if (!entries.has(archivePath)) {
        entries.set(archivePath, new Uint8Array(await Bun.file(join(assetsDir, rel)).arrayBuffer()));
      }
    }
  }

  const zipInputs: ZipEntryInput[] = Array.from(entries.entries()).map(([path, data]) => ({
    path,
    data,
  }));
  const archive = createZip(zipInputs);

  const sha256 = new Bun.CryptoHasher("sha256").update(archive).digest("hex");
  const outFile = resolve(
    options.outFile ?? join(appDir, "dist", `${slugify(manifest.name)}-${manifest.version}.ctapp`)
  );
  mkdirSync(dirname(outFile), { recursive: true });
  await Bun.write(outFile, archive);

  return {
    manifest,
    outFile,
    sha256,
    bytes: archive.byteLength,
    files: zipInputs.map((z) => z.path).sort(),
  };
}
