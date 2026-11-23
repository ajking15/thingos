/**
 * Zero-dependency standards-compliant ZIP archive writer using Bun built-ins
 * (`Bun.hash.crc32` + `Bun.deflateSync`). Produces deterministic archives
 * verified by `crates/daemon/src/installer.rs`.
 */

export interface ZipEntryInput {
  /** Forward-slash relative path inside the archive (no leading `/` or `..`). */
  path: string;
  data: Uint8Array;
}

const encoder = new TextEncoder();

export function normalizeZipPath(raw: string): string {
  const cleaned = raw.replaceAll("\\", "/").replace(/^\/+/, "");
  const parts = cleaned.split("/").filter((p) => p.length > 0 && p !== ".");
  if (parts.length === 0 || parts.some((p) => p === "..")) {
    throw new Error(`Unsafe archive path: ${raw}`);
  }
  return parts.join("/");
}

export function createZip(entries: ZipEntryInput[]): Uint8Array {
  const sorted = [...entries]
    .map((e) => ({ path: normalizeZipPath(e.path), data: e.data }))
    .sort((a, b) => a.path.localeCompare(b.path));

  const localParts: Uint8Array[] = [];
  const centralParts: Uint8Array[] = [];
  let offset = 0;

  for (const entry of sorted) {
    const nameBytes = encoder.encode(entry.path);
    const uncompressed = entry.data;
    const crc = Bun.hash.crc32(uncompressed) >>> 0;

    // Use DEFLATE (method 8) only when it actually saves bytes.
    const deflated = Bun.deflateSync(uncompressed);
    const useDeflate = deflated.byteLength < uncompressed.byteLength;
    const method = useDeflate ? 8 : 0;
    const payload = useDeflate ? deflated : uncompressed;

    // Local file header (30 bytes + name)
    const localHeader = new Uint8Array(30 + nameBytes.byteLength);
    const lv = new DataView(localHeader.buffer);
    lv.setUint32(0, 0x04034b50, true); // local file header signature
    lv.setUint16(4, 20, true); // version needed: 2.0
    lv.setUint16(6, 0x0800, true); // UTF-8 filename flag
    lv.setUint16(8, method, true);
    lv.setUint16(10, 0, true); // mod time (deterministic)
    lv.setUint16(12, 0x0021, true); // mod date (1980-01-01)
    lv.setUint32(14, crc, true);
    lv.setUint32(18, payload.byteLength, true);
    lv.setUint32(22, uncompressed.byteLength, true);
    lv.setUint16(26, nameBytes.byteLength, true);
    lv.setUint16(28, 0, true); // extra field len
    localHeader.set(nameBytes, 30);

    localParts.push(localHeader, payload);

    // Central directory header (46 bytes + name)
    const centralHeader = new Uint8Array(46 + nameBytes.byteLength);
    const cv = new DataView(centralHeader.buffer);
    cv.setUint32(0, 0x02014b50, true); // central file header signature
    cv.setUint16(4, 20, true); // version made by
    cv.setUint16(6, 20, true); // version needed
    cv.setUint16(8, 0x0800, true); // UTF-8 flag
    cv.setUint16(10, method, true);
    cv.setUint16(12, 0, true);
    cv.setUint16(14, 0x0021, true);
    cv.setUint32(16, crc, true);
    cv.setUint32(20, payload.byteLength, true);
    cv.setUint32(24, uncompressed.byteLength, true);
    cv.setUint16(28, nameBytes.byteLength, true);
    cv.setUint16(30, 0, true); // extra len
    cv.setUint16(32, 0, true); // comment len
    cv.setUint16(34, 0, true); // disk number
    cv.setUint16(36, 0, true); // internal attrs
    cv.setUint32(38, 0, true); // external attrs
    cv.setUint32(42, offset, true); // relative offset of local header
    centralHeader.set(nameBytes, 46);

    centralParts.push(centralHeader);
    offset += localHeader.byteLength + payload.byteLength;
  }

  const centralSize = centralParts.reduce((sum, p) => sum + p.byteLength, 0);

  // End of central directory record (22 bytes)
  const eocd = new Uint8Array(22);
  const ev = new DataView(eocd.buffer);
  ev.setUint32(0, 0x06054b50, true);
  ev.setUint16(4, 0, true); // disk number
  ev.setUint16(6, 0, true); // start disk
  ev.setUint16(8, sorted.length, true);
  ev.setUint16(10, sorted.length, true);
  ev.setUint32(12, centralSize, true);
  ev.setUint32(16, offset, true);
  ev.setUint16(20, 0, true); // comment len

  const totalSize = offset + centralSize + eocd.byteLength;
  const out = new Uint8Array(totalSize);
  let pos = 0;
  for (const part of localParts) {
    out.set(part, pos);
    pos += part.byteLength;
  }
  for (const part of centralParts) {
    out.set(part, pos);
    pos += part.byteLength;
  }
  out.set(eocd, pos);
  return out;
}
