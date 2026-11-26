import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { buildCtapp } from "./build.ts";
import { validateManifest } from "./manifest.ts";
import { daemonBaseUrl, resolveToken } from "./push.ts";
import { createZip, normalizeZipPath } from "./zip.ts";

describe("zip", () => {
  test("creates deterministic zip with EOCD signature", () => {
    const a = createZip([
      { path: "b.txt", data: new TextEncoder().encode("hello ".repeat(40)) },
      { path: "a.txt", data: new TextEncoder().encode("hi") },
    ]);
    const b = createZip([
      { path: "a.txt", data: new TextEncoder().encode("hi") },
      { path: "b.txt", data: new TextEncoder().encode("hello ".repeat(40)) },
    ]);
    expect(a).toEqual(b);
    // Local file header signature PK\x03\x04
    expect(a[0]).toBe(0x50);
    expect(a[1]).toBe(0x4b);
    expect(a[2]).toBe(0x03);
    expect(a[3]).toBe(0x04);
  });

  test("rejects path traversal", () => {
    expect(() => normalizeZipPath("../evil.txt")).toThrow();
    expect(normalizeZipPath("./app/index.html")).toBe("app/index.html");
  });
});

describe("manifest", () => {
  test("rejects nil uuid and missing entries", () => {
    expect(() =>
      validateManifest({
        id: "00000000-0000-0000-0000-000000000000",
        name: "Bad",
        version: "1.0.0",
        icon: "icon.png",
        app: { entry: "index.html" },
      })
    ).toThrow();
    expect(() =>
      validateManifest({
        id: "019a4f12-8b3c-7000-8000-000000000001",
        name: "Empty",
        version: "1.0.0",
        icon: "icon.png",
      })
    ).toThrow();
  });
});

describe("buildCtapp", () => {
  test("packages home-assistant app and widget", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "ctapp-test-"));
    try {
      const outFile = join(tmp, "home-assistant.ctapp");
      const res = await buildCtapp({
        appDir: resolve(import.meta.dir, "../../apps/home-assistant"),
        outFile,
      });
      expect(res.manifest.id).toBe("019a4f12-8b3c-7000-8000-000000000001");
      expect(res.files).toContain("manifest.json");
      expect(res.files).toContain("app/index.html");
      expect(res.files).toContain("widgets/lights.mjs");
      expect(res.sha256).toHaveLength(64);
      expect(res.bytes).toBeGreaterThan(200);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("daemonBaseUrl", () => {
  test("normalizes host formats", () => {
    expect(daemonBaseUrl("superbird.local")).toBe("http://superbird.local:8891");
    expect(daemonBaseUrl("127.0.0.1:9000")).toBe("http://127.0.0.1:9000");
    expect(daemonBaseUrl("http://10.0.0.2:8891/")).toBe("http://10.0.0.2:8891");
  });
});

test("admin token: flag, then env, then the local token file for localhost only", () => {
  const dir = mkdtempSync(join(tmpdir(), "ctapp-token-"));
  const file = join(dir, "admin-token");
  writeFileSync(file, "filetoken\n");
  const saved = { ...process.env };
  try {
    delete process.env.SUPERBIRD_ADMIN_TOKEN;
    delete process.env.SUPERBIRD_INSTALL_TOKEN;
    process.env.SUPERBIRD_ADMIN_TOKEN_FILE = file;
    expect(resolveToken("flag", "http://127.0.0.1:8891")).toBe("flag");
    expect(resolveToken(undefined, "http://127.0.0.1:8891")).toBe("filetoken");
    expect(resolveToken(undefined, "http://superbird.local:8891")).toBeUndefined();
    process.env.SUPERBIRD_ADMIN_TOKEN = "envtoken";
    expect(resolveToken(undefined, "http://superbird.local:8891")).toBe("envtoken");
  } finally {
    process.env = saved;
    rmSync(dir, { recursive: true, force: true });
  }
});
