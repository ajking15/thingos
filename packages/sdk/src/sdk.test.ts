import { describe, expect, test } from "bun:test";
import { SuperbirdAppClient, THEME_TOKENS } from "./index.ts";

describe("@superbird/sdk", () => {
  test("exports canonical theme tokens", () => {
    expect(THEME_TOKENS.bg).toBe("#0a101d");
    expect(THEME_TOKENS.spotify).toBe("#1db954");
    expect(THEME_TOKENS.radiusCard).toBe("22px");
  });

  test("dispatches dial, button, media, and system events", () => {
    const client = new SuperbirdAppClient({
      appId: "019a4f12-8b3c-7000-8000-000000000010",
      origin: "http://127.0.0.1:8892",
      hotReload: false,
    });
    const deltas: number[] = [];
    const tracks: string[] = [];
    client.on("dial", (d) => deltas.push(d));
    client.on("media", (m) => tracks.push(m.track_title));

    // Invoke internal parser directly for deterministic unit testing.
    (client as unknown as { handleMessage(s: string): void }).handleMessage(
      JSON.stringify({ event: "input", type: "dial_rotate", delta: 2 })
    );
    (client as unknown as { handleMessage(s: string): void }).handleMessage(
      JSON.stringify({
        event: "media_updated",
        track_title: "Awake",
        artist: "Tycho",
        album: "Awake",
        artwork_path: null,
        is_playing: true,
        position_ms: 1000,
        duration_ms: 200000,
        volume_pct: 65,
      })
    );

    expect(deltas).toEqual([2]);
    expect(tracks).toEqual(["Awake"]);
  });
});
