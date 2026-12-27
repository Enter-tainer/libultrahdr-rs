// Pure TypeScript JPEG / UltraHDR (ISO 21496-1 + XMP + MPF) parser and lossless muxer.
// Mirrors libultrahdr's container structure so outputs are interoperable with
// libultrahdr, Chrome, Android, iOS/macOS, and Adobe Lightroom.

export type ColorGamut = "srgb" | "p3" | "bt2020";

export interface GainMapMetadata {
  /** Log2 min boost per channel [R, G, B] */
  gainMapMin: [number, number, number];
  /** Log2 max boost per channel [R, G, B] */
  gainMapMax: [number, number, number];
  /** Encoding gamma per channel [R, G, B] */
  gamma: [number, number, number];
  /** Linear SDR offset per channel [R, G, B] */
  offsetSdr: [number, number, number];
  /** Linear HDR offset per channel [R, G, B] */
  offsetHdr: [number, number, number];
  /** Log2 base headroom (typically 0) */
  hdrCapacityMin: number;
  /** Log2 alternate HDR headroom (e.g. log2(peakNits / 203)) */
  hdrCapacityMax: number;
  /** Whether gain map applies in base color space */
  useBaseColorSpace: boolean;
  /** True when base image is HDR (unsupported for 8-bit SDR base bake) */
  backwardDirection: boolean;
}

export interface JpegSegment {
  marker: number;
  /** Offset of the 0xFF marker byte inside the image buffer */
  offset: number;
  /** Total byte length including 2-byte marker and 2-byte length field */
  totalLength: number;
  /** Payload bytes (excluding 2-byte marker and 2-byte length field) */
  payload: Uint8Array;
}

export interface ParsedJpegImage {
  /** Start offset of SOI in the outer file buffer */
  start: number;
  /** Exclusive end offset (right after EOI) in the outer file buffer */
  end: number;
  /** Offset of SOS marker relative to `start`, or -1 if not found */
  sosOffset: number;
  width: number;
  height: number;
  subsampling: string;
  segments: JpegSegment[];
  exifPayload: Uint8Array | null;
  iccChunks: Uint8Array[];
  iccProfile: Uint8Array | null;
  xmpStrings: string[];
  iso21496Payload: Uint8Array | null;
  mpfPayload: Uint8Array | null;
  /** Offset of the MPF APP2 marker relative to `start`, or -1 */
  mpfMarkerOffset: number;
}

export interface ParsedUltraHdr {
  primary: ParsedJpegImage;
  gainMap: ParsedJpegImage;
  metadata: GainMapMetadata;
  primaryBytes: Uint8Array;
  gainMapBytes: Uint8Array;
  gamut: ColorGamut | null;
}

const XMP_NAMESPACE = "http://ns.adobe.com/xap/1.0/\0";
const ISO_NAMESPACE = "urn:iso:std:iso:ts:21496:-1\0";
const ICC_SIGNATURE = "ICC_PROFILE\0";
const MPF_SIGNATURE = "MPF\0";
const EXIF_SIGNATURE = "Exif\0\0";

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8");

function startsWithAscii(bytes: Uint8Array, prefix: string): boolean {
  if (bytes.length < prefix.length) return false;
  for (let i = 0; i < prefix.length; i++) {
    if (bytes[i] !== prefix.charCodeAt(i)) return false;
  }
  return true;
}

function readU16BE(buf: Uint8Array, off: number): number {
  return (buf[off] << 8) | buf[off + 1];
}

function readU32BE(buf: Uint8Array, off: number): number {
  return (
    ((buf[off] << 24) |
      (buf[off + 1] << 16) |
      (buf[off + 2] << 8) |
      buf[off + 3]) >>>
    0
  );
}

function readS32BE(buf: Uint8Array, off: number): number {
  return (
    (buf[off] << 24) | (buf[off + 1] << 16) | (buf[off + 2] << 8) | buf[off + 3]
  );
}

function readU16LE(buf: Uint8Array, off: number): number {
  return buf[off] | (buf[off + 1] << 8);
}

function readU32LE(buf: Uint8Array, off: number): number {
  return (
    (buf[off] |
      (buf[off + 1] << 8) |
      (buf[off + 2] << 16) |
      (buf[off + 3] << 24)) >>>
    0
  );
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let pos = 0;
  for (const p of parts) {
    out.set(p, pos);
    pos += p.length;
  }
  return out;
}

/**
 * Parse one JPEG image starting at `startOffset` (must point to FF D8).
 */
export function parseJpegImage(
  buf: Uint8Array,
  startOffset = 0,
): ParsedJpegImage | null {
  if (
    startOffset + 2 > buf.length ||
    buf[startOffset] !== 0xff ||
    buf[startOffset + 1] !== 0xd8
  ) {
    return null;
  }

  let pos = startOffset + 2;
  let sosOffset = -1;
  let end = buf.length;
  let width = 0;
  let height = 0;
  let subsampling = "";
  const segments: JpegSegment[] = [];
  let exifPayload: Uint8Array | null = null;
  const iccChunkMap = new Map<number, Uint8Array>();
  const iccChunks: Uint8Array[] = [];
  const xmpStrings: string[] = [];
  let iso21496Payload: Uint8Array | null = null;
  let mpfPayload: Uint8Array | null = null;
  let mpfMarkerOffset = -1;

  while (pos < buf.length - 1) {
    if (buf[pos] !== 0xff) {
      pos++;
      continue;
    }
    const markerStart = pos;
    while (pos < buf.length && buf[pos] === 0xff) {
      pos++;
    }
    if (pos >= buf.length) break;
    const marker = buf[pos++];

    if (marker === 0xd9) {
      // EOI
      end = pos;
      break;
    }
    if (
      marker === 0x00 ||
      (marker >= 0xd0 && marker <= 0xd7) ||
      marker === 0x01
    ) {
      continue;
    }
    if (marker === 0xda) {
      // SOS: record first SOS offset, then scan entropy data to EOI (handling progressive multi-SOS)
      if (sosOffset === -1) {
        sosOffset = markerStart - startOffset;
      }
      if (pos + 2 > buf.length) break;
      const len = readU16BE(buf, pos);
      pos += len;
      while (pos < buf.length - 1) {
        if (buf[pos] === 0xff) {
          const next = buf[pos + 1];
          if (next === 0x00 || (next >= 0xd0 && next <= 0xd7)) {
            pos += 2;
            continue;
          }
          if (next === 0xff) {
            pos++;
            continue;
          }
          break;
        }
        pos++;
      }
      continue;
    }

    if (pos + 2 > buf.length) break;
    const segLen = readU16BE(buf, pos);
    if (segLen < 2 || pos + segLen > buf.length) break;
    const payload = buf.subarray(pos + 2, pos + segLen);
    const totalLength = pos + segLen - markerStart;

    if (sosOffset === -1) {
      segments.push({
        marker,
        offset: markerStart - startOffset,
        totalLength,
        payload,
      });
    }

    // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
    if (
      (marker >= 0xc0 && marker <= 0xc3) ||
      (marker >= 0xc5 && marker <= 0xc7) ||
      (marker >= 0xc9 && marker <= 0xcb) ||
      (marker >= 0xcd && marker <= 0xcf)
    ) {
      if (payload.length >= 6) {
        height = readU16BE(payload, 1);
        width = readU16BE(payload, 3);
        const ncomp = payload[5];
        if (ncomp === 1) {
          subsampling = "4:0:0";
        } else if (ncomp === 3 && payload.length >= 6 + 9) {
          const h0 = payload[7] >> 4;
          const v0 = payload[7] & 0x0f;
          const h1 = payload[10] >> 4;
          const v1 = payload[10] & 0x0f;
          const h2 = payload[13] >> 4;
          const v2 = payload[13] & 0x0f;
          if (h1 === 1 && v1 === 1 && h2 === 1 && v2 === 1) {
            if (h0 === 1 && v0 === 1) subsampling = "4:4:4";
            else if (h0 === 2 && v0 === 2) subsampling = "4:2:0";
            else if (h0 === 2 && v0 === 1) subsampling = "4:2:2";
            else if (h0 === 1 && v0 === 2) subsampling = "4:4:0";
            else subsampling = `${h0}x${v0}`;
          } else {
            subsampling = `${h0}x${v0}/${h1}x${v1}/${h2}x${v2}`;
          }
        } else {
          subsampling = `${ncomp}ch`;
        }
      }
    } else if (marker === 0xe1) {
      if (startsWithAscii(payload, EXIF_SIGNATURE) && !exifPayload) {
        exifPayload = payload;
      } else if (startsWithAscii(payload, XMP_NAMESPACE)) {
        xmpStrings.push(
          textDecoder.decode(payload.subarray(XMP_NAMESPACE.length)),
        );
      }
    } else if (marker === 0xe2) {
      if (startsWithAscii(payload, ICC_SIGNATURE) && payload.length > 14) {
        iccChunks.push(payload);
        const seqNo = payload[12];
        iccChunkMap.set(seqNo, payload.subarray(14));
      } else if (startsWithAscii(payload, ISO_NAMESPACE)) {
        iso21496Payload = payload.subarray(ISO_NAMESPACE.length);
      } else if (startsWithAscii(payload, MPF_SIGNATURE) && !mpfPayload) {
        mpfPayload = payload;
        mpfMarkerOffset = markerStart - startOffset;
      }
    }

    pos += segLen;
  }

  let iccProfile: Uint8Array | null = null;
  if (iccChunkMap.size > 0) {
    const ordered = Array.from(iccChunkMap.entries())
      .sort((a, b) => a[0] - b[0])
      .map(([, chunk]) => chunk);
    iccProfile = concatBytes(ordered);
  }

  return {
    start: startOffset,
    end,
    sosOffset,
    width,
    height,
    subsampling,
    segments,
    exifPayload,
    iccChunks,
    iccProfile,
    xmpStrings,
    iso21496Payload,
    mpfPayload,
    mpfMarkerOffset,
  };
}

/**
 * Locate secondary image offsets from an MPF APP2 payload.
 */
function parseMpfSecondaryOffsets(
  mpfPayload: Uint8Array,
  mpfMarkerOffsetInFile: number,
): Array<{ offset: number; size: number }> {
  if (!startsWithAscii(mpfPayload, MPF_SIGNATURE) || mpfPayload.length < 16) {
    return [];
  }
  // MPF TIFF header starts right after "MPF\0" (4 bytes).
  // Relative offsets in MPF entries are relative to this TIFF header start
  // (= mpfMarkerOffset + 2 marker + 2 length + 4 "MPF\0" = mpfMarkerOffset + 8).
  const tiffStart = 4;
  const tiffFileBase = mpfMarkerOffsetInFile + 8;
  const bigEndian =
    mpfPayload[tiffStart] === 0x4d && mpfPayload[tiffStart + 1] === 0x4d;
  const littleEndian =
    mpfPayload[tiffStart] === 0x49 && mpfPayload[tiffStart + 1] === 0x49;
  if (!bigEndian && !littleEndian) return [];

  const u16 = (off: number) =>
    bigEndian ? readU16BE(mpfPayload, off) : readU16LE(mpfPayload, off);
  const u32 = (off: number) =>
    bigEndian ? readU32BE(mpfPayload, off) : readU32LE(mpfPayload, off);

  const ifdRelOffset = u32(tiffStart + 4);
  const ifdPos = tiffStart + ifdRelOffset;
  if (ifdPos + 2 > mpfPayload.length) return [];

  const tagCount = u16(ifdPos);
  let mpEntryOffset = -1;
  let mpEntryBytes = 0;

  for (let i = 0; i < tagCount; i++) {
    const entryPos = ifdPos + 2 + i * 12;
    if (entryPos + 12 > mpfPayload.length) break;
    const tag = u16(entryPos);
    const count = u32(entryPos + 4);
    const valueOrOffset = u32(entryPos + 8);
    if (tag === 0xb002) {
      mpEntryOffset = tiffStart + valueOrOffset;
      mpEntryBytes = count;
      break;
    }
  }

  if (mpEntryOffset < 0 || mpEntryBytes < 32) return [];
  const results: Array<{ offset: number; size: number }> = [];
  const numImages = Math.floor(mpEntryBytes / 16);
  for (let i = 1; i < numImages; i++) {
    const p = mpEntryOffset + i * 16;
    if (p + 16 > mpfPayload.length) break;
    const size = u32(p + 4);
    const relOff = u32(p + 8);
    if (size > 0 && relOff > 0) {
      results.push({ offset: tiffFileBase + relOff, size });
    }
  }
  return results;
}

/**
 * Decode ISO/TS 21496-1 binary gain map metadata (version 0).
 */
export function parseIso21496Metadata(
  data: Uint8Array,
): GainMapMetadata | null {
  if (data.length < 5) return null;
  let pos = 0;
  const minVersion = readU16BE(data, pos);
  pos += 2;
  // writer_version
  pos += 2;
  if (minVersion !== 0) return null;
  // Primary image carries a 4-byte version-only ISO box (no flags or payload)
  if (pos >= data.length) return null;

  const flags = data[pos++];
  const isMultiChannel = (flags & 0x80) !== 0;
  const useBaseColorSpace = (flags & 0x40) !== 0;
  const backwardDirection = (flags & 0x04) !== 0;
  const useCommonDenom = (flags & 0x08) !== 0;
  const channelCount = isMultiChannel ? 3 : 1;

  const readU32 = () => {
    if (pos + 4 > data.length) throw new Error("truncated ISO 21496-1");
    const v = readU32BE(data, pos);
    pos += 4;
    return v;
  };
  const readS32 = () => {
    if (pos + 4 > data.length) throw new Error("truncated ISO 21496-1");
    const v = readS32BE(data, pos);
    pos += 4;
    return v;
  };

  try {
    let baseHeadroom: number;
    let altHeadroom: number;
    const gainMapMin: [number, number, number] = [0, 0, 0];
    const gainMapMax: [number, number, number] = [0, 0, 0];
    const gamma: [number, number, number] = [1, 1, 1];
    const offsetSdr: [number, number, number] = [0, 0, 0];
    const offsetHdr: [number, number, number] = [0, 0, 0];

    if (useCommonDenom) {
      const denom = readU32();
      if (denom === 0) return null;
      baseHeadroom = readU32() / denom;
      altHeadroom = readU32() / denom;
      for (let c = 0; c < channelCount; c++) {
        gainMapMin[c] = readS32() / denom;
        gainMapMax[c] = readS32() / denom;
        gamma[c] = readU32() / denom;
        offsetSdr[c] = readS32() / denom;
        offsetHdr[c] = readS32() / denom;
      }
    } else {
      const baseN = readU32();
      const baseD = readU32();
      const altN = readU32();
      const altD = readU32();
      if (baseD === 0 || altD === 0) return null;
      baseHeadroom = baseN / baseD;
      altHeadroom = altN / altD;
      for (let c = 0; c < channelCount; c++) {
        const minN = readS32();
        const minD = readU32();
        const maxN = readS32();
        const maxD = readU32();
        const gamN = readU32();
        const gamD = readU32();
        const sdrN = readS32();
        const sdrD = readU32();
        const hdrN = readS32();
        const hdrD = readU32();
        if (!minD || !maxD || !gamD || !sdrD || !hdrD) return null;
        gainMapMin[c] = minN / minD;
        gainMapMax[c] = maxN / maxD;
        gamma[c] = gamN / gamD;
        offsetSdr[c] = sdrN / sdrD;
        offsetHdr[c] = hdrN / hdrD;
      }
    }

    if (channelCount === 1) {
      gainMapMin[1] = gainMapMin[2] = gainMapMin[0];
      gainMapMax[1] = gainMapMax[2] = gainMapMax[0];
      gamma[1] = gamma[2] = gamma[0];
      offsetSdr[1] = offsetSdr[2] = offsetSdr[0];
      offsetHdr[1] = offsetHdr[2] = offsetHdr[0];
    }

    return {
      gainMapMin,
      gainMapMax,
      gamma,
      offsetSdr,
      offsetHdr,
      hdrCapacityMin: baseHeadroom,
      hdrCapacityMax: altHeadroom,
      useBaseColorSpace,
      backwardDirection,
    };
  } catch {
    return null;
  }
}

/**
 * Parse XMP hdrgm: metadata (supports both scalar attributes and rdf:Seq 3-channel elements).
 */
export function parseXmpGainMapMetadata(
  xmpStrings: string[],
): GainMapMetadata | null {
  for (const xmp of xmpStrings) {
    if (!xmp.includes("hdrgm:") && !xmp.includes("hdr-gain-map")) continue;

    const readTriple = (
      name: string,
      fallback: number,
    ): [number, number, number] | null => {
      // Attribute form: hdrgm:Name="1.23"
      const attrRe = new RegExp(`hdrgm:${name}\\s*=\\s*"([^"]+)"`);
      const attrMatch = xmp.match(attrRe);
      if (attrMatch) {
        const v = Number(attrMatch[1]);
        if (!Number.isFinite(v)) return null;
        return [v, v, v];
      }
      // Element rdf:Seq form: <hdrgm:Name><rdf:Seq><rdf:li>...</rdf:li>...</rdf:Seq></hdrgm:Name>
      const elemRe = new RegExp(
        `<hdrgm:${name}[^>]*>([\\s\\S]*?)</hdrgm:${name}>`,
      );
      const elemMatch = xmp.match(elemRe);
      if (elemMatch) {
        const items = Array.from(
          elemMatch[1].matchAll(/<rdf:li[^>]*>([^<]+)<\/rdf:li>/g),
        ).map((m) => Number(m[1].trim()));
        if (items.length === 1 && Number.isFinite(items[0])) {
          return [items[0], items[0], items[0]];
        }
        if (items.length >= 3 && items.slice(0, 3).every(Number.isFinite)) {
          return [items[0], items[1], items[2]];
        }
      }
      return [fallback, fallback, fallback];
    };

    const readScalar = (name: string): number | null => {
      const attrRe = new RegExp(`hdrgm:${name}\\s*=\\s*"([^"]+)"`);
      const m = xmp.match(attrRe);
      if (!m) return null;
      const v = Number(m[1]);
      return Number.isFinite(v) ? v : null;
    };

    const hasGainMapMax =
      xmp.includes("hdrgm:GainMapMax") && xmp.includes("hdrgm:HDRCapacityMax");
    if (!hasGainMapMax) continue;

    const gainMapMax = readTriple("GainMapMax", NaN);
    const hdrCapacityMax = readScalar("HDRCapacityMax");
    if (
      !gainMapMax ||
      !Number.isFinite(gainMapMax[0]) ||
      hdrCapacityMax === null
    ) {
      continue;
    }

    const gainMapMin = readTriple("GainMapMin", 0) ?? [0, 0, 0];
    const gamma = readTriple("Gamma", 1) ?? [1, 1, 1];
    const offsetSdr = readTriple("OffsetSDR", 1 / 64) ?? [
      1 / 64,
      1 / 64,
      1 / 64,
    ];
    const offsetHdr = readTriple("OffsetHDR", 1 / 64) ?? [
      1 / 64,
      1 / 64,
      1 / 64,
    ];
    const hdrCapacityMin = readScalar("HDRCapacityMin") ?? 0;
    const baseIsHdrMatch = xmp.match(
      /hdrgm:BaseRenditionIsHDR\s*=\s*"([^"]+)"/i,
    );
    const backwardDirection =
      baseIsHdrMatch !== null && baseIsHdrMatch[1].toLowerCase() === "true";

    return {
      gainMapMin,
      gainMapMax,
      gamma,
      offsetSdr,
      offsetHdr,
      hdrCapacityMin,
      hdrCapacityMax,
      useBaseColorSpace: true,
      backwardDirection,
    };
  }
  return null;
}

/**
 * Probe a JPEG buffer to check if it is an UltraHDR JPEG with a GainMap.
 */
export function parseUltraHdrJpeg(bytes: Uint8Array): ParsedUltraHdr | null {
  const primary = parseJpegImage(bytes, 0);
  if (!primary || primary.width === 0 || primary.height === 0) return null;

  // Candidate offsets for the secondary GainMap JPEG:
  const candidateOffsets: number[] = [];
  if (primary.mpfPayload && primary.mpfMarkerOffset >= 0) {
    for (const entry of parseMpfSecondaryOffsets(
      primary.mpfPayload,
      primary.mpfMarkerOffset,
    )) {
      if (entry.offset > 0 && entry.offset < bytes.length - 2) {
        candidateOffsets.push(entry.offset);
      }
    }
  }
  // Fallback: scan for SOI markers after primary EOI
  if (primary.end < bytes.length - 2) {
    let scan = primary.end;
    while (scan < bytes.length - 1) {
      if (bytes[scan] === 0xff && bytes[scan + 1] === 0xd8) {
        if (!candidateOffsets.includes(scan)) {
          candidateOffsets.push(scan);
        }
        const parsed = parseJpegImage(bytes, scan);
        if (parsed && parsed.end > scan) {
          scan = parsed.end;
          continue;
        }
      }
      scan++;
    }
  }

  for (const off of candidateOffsets) {
    const sec = parseJpegImage(bytes, off);
    if (!sec || sec.width === 0 || sec.height === 0) continue;
    // Prefer ISO 21496-1 over XMP (same precedence as libultrahdr)
    const meta =
      (sec.iso21496Payload
        ? parseIso21496Metadata(sec.iso21496Payload)
        : null) ?? parseXmpGainMapMetadata(sec.xmpStrings);
    if (meta) {
      return {
        primary,
        gainMap: sec,
        metadata: meta,
        primaryBytes: bytes.subarray(primary.start, primary.end),
        gainMapBytes: bytes.subarray(sec.start, sec.end),
        gamut: detectIccColorGamut(primary.iccProfile),
      };
    }
  }

  return null;
}

export interface JpegSummary {
  width: number;
  height: number;
  fileSize: number;
  primarySize: number;
  subsampling: string;
  gamut: ColorGamut | null;
  hasGainMap: boolean;
  gainMap?: {
    width: number;
    height: number;
    size: number;
    subsampling: string;
    targetPeakNits: number;
    hdrCapacityMaxStops: number;
    bytes: Uint8Array;
  };
  hasMotionPhoto: boolean;
  videoSize?: number;
}

/**
 * Inspect a JPEG (plain SDR, UltraHDR, or Motion Photo) for UI display.
 */
export function inspectJpegSummary(bytes: Uint8Array): JpegSummary | null {
  const uhdr = parseUltraHdrJpeg(bytes);
  const primary = uhdr ? uhdr.primary : parseJpegImage(bytes, 0);
  if (!primary || primary.width === 0 || primary.height === 0) return null;

  const gamut = uhdr ? uhdr.gamut : detectIccColorGamut(primary.iccProfile);
  const allXmp = primary.xmpStrings.join("\n");
  const hasMotionPhoto =
    allXmp.includes("GCamera:MotionPhoto") ||
    allXmp.includes('Semantic="MotionPhoto"');

  const mediaEnd = uhdr ? uhdr.gainMap.end : primary.end;
  let videoSize: number | undefined;
  if (hasMotionPhoto && bytes.length > mediaEnd) {
    videoSize = bytes.length - mediaEnd;
  }

  return {
    width: primary.width,
    height: primary.height,
    fileSize: bytes.length,
    primarySize: primary.end - primary.start,
    subsampling: primary.subsampling || "?",
    gamut,
    hasGainMap: Boolean(uhdr),
    gainMap: uhdr
      ? {
          width: uhdr.gainMap.width,
          height: uhdr.gainMap.height,
          size: uhdr.gainMap.end - uhdr.gainMap.start,
          subsampling: uhdr.gainMap.subsampling || "?",
          targetPeakNits: Math.pow(2, uhdr.metadata.hdrCapacityMax) * 203.0,
          hdrCapacityMaxStops: uhdr.metadata.hdrCapacityMax,
          bytes: uhdr.gainMapBytes,
        }
      : undefined,
    hasMotionPhoto,
    videoSize,
  };
}

/**
 * Strip APP1 EXIF from a JPEG slice before feeding it to createImageBitmap so
 * browsers never auto-rotate the primary image relative to the unrotated GainMap.
 */
export function createDecodeBlobWithoutExif(
  jpegBytes: Uint8Array,
  parsed: ParsedJpegImage,
): Blob {
  const exifSeg = parsed.segments.find(
    (s) => s.marker === 0xe1 && startsWithAscii(s.payload, EXIF_SIGNATURE),
  );
  if (!exifSeg) {
    return new Blob([jpegBytes as BlobPart], { type: "image/jpeg" });
  }
  const before = jpegBytes.subarray(0, exifSeg.offset);
  const after = jpegBytes.subarray(exifSeg.offset + exifSeg.totalLength);
  return new Blob([before as BlobPart, after as BlobPart], {
    type: "image/jpeg",
  });
}

// ---- ICC gamut detection (matches ultrahdr-bake/src/color.rs) ----

const MATCH_TOLERANCE = 0.005;
const PRIMARIES_BT709: [number, number][] = [
  [0.64, 0.33],
  [0.3, 0.6],
  [0.15, 0.06],
];
const PRIMARIES_P3: [number, number][] = [
  [0.68, 0.32],
  [0.265, 0.69],
  [0.15, 0.06],
];
const PRIMARIES_BT2020: [number, number][] = [
  [0.708, 0.292],
  [0.17, 0.797],
  [0.131, 0.046],
];

function findIccTag(icc: Uint8Array, sig: string): Uint8Array | null {
  if (icc.length < 132) return null;
  const tagCount = readU32BE(icc, 128);
  const tableEnd = 132 + tagCount * 12;
  if (tableEnd > icc.length) return null;
  for (let i = 0; i < tagCount; i++) {
    const off = 132 + i * 12;
    if (
      icc[off] === sig.charCodeAt(0) &&
      icc[off + 1] === sig.charCodeAt(1) &&
      icc[off + 2] === sig.charCodeAt(2) &&
      icc[off + 3] === sig.charCodeAt(3)
    ) {
      const dataOff = readU32BE(icc, off + 4);
      const dataSize = readU32BE(icc, off + 8);
      if (dataOff + dataSize <= icc.length) {
        return icc.subarray(dataOff, dataOff + dataSize);
      }
    }
  }
  return null;
}

function parseXyzPrimary(
  icc: Uint8Array,
  tag: string,
): [number, number] | null {
  const data = findIccTag(icc, tag);
  if (!data || data.length < 20 || !startsWithAscii(data, "XYZ ")) return null;
  const x = readS32BE(data, 8) / 65536;
  const y = readS32BE(data, 12) / 65536;
  const z = readS32BE(data, 16) / 65536;
  const sum = x + y + z;
  if (sum <= 1e-6) return null;
  return [x / sum, y / sum];
}

function primariesClose(a: [number, number][], b: [number, number][]): boolean {
  for (let i = 0; i < 3; i++) {
    if (
      Math.abs(a[i][0] - b[i][0]) > MATCH_TOLERANCE ||
      Math.abs(a[i][1] - b[i][1]) > MATCH_TOLERANCE
    ) {
      return false;
    }
  }
  return true;
}

export function detectIccColorGamut(icc: Uint8Array | null): ColorGamut | null {
  if (!icc) return null;
  const r = parseXyzPrimary(icc, "rXYZ");
  const g = parseXyzPrimary(icc, "gXYZ");
  const b = parseXyzPrimary(icc, "bXYZ");
  if (r && g && b) {
    const p = [r, g, b];
    if (primariesClose(p, PRIMARIES_P3)) return "p3";
    if (primariesClose(p, PRIMARIES_BT2020)) return "bt2020";
    if (primariesClose(p, PRIMARIES_BT709)) return "srgb";
  }

  const desc = findIccTag(icc, "desc");
  if (desc && desc.length >= 12) {
    let text = "";
    if (startsWithAscii(desc, "desc")) {
      const len = readU32BE(desc, 8);
      if (12 + len <= desc.length) {
        text = textDecoder.decode(desc.subarray(12, 12 + len));
      }
    } else if (startsWithAscii(desc, "mluc") && desc.length >= 28) {
      const strLen = readU32BE(desc, 20);
      const strOff = readU32BE(desc, 24);
      if (strOff + strLen <= desc.length) {
        text = new TextDecoder("utf-16be").decode(
          desc.subarray(strOff, strOff + strLen),
        );
      }
    }
    const lower = text.toLowerCase();
    if (lower.includes("p3")) return "p3";
    if (lower.includes("2020") || lower.includes("2100")) return "bt2020";
    if (lower.includes("srgb") || lower.includes("709")) return "srgb";
  }
  return null;
}

export function gamutLabel(g: ColorGamut): string {
  switch (g) {
    case "srgb":
      return "BT.709 / sRGB";
    case "p3":
      return "Display P3";
    case "bt2020":
      return "BT.2100 / Rec.2020";
  }
}

// ---- UltraHDR Container Serialization (ISO 21496-1 + XMP + MPF) ----

export function makeAppSegment(
  marker: number,
  payload: Uint8Array,
): Uint8Array {
  const len = payload.length + 2;
  const out = new Uint8Array(2 + len);
  out[0] = 0xff;
  out[1] = marker;
  out[2] = (len >> 8) & 0xff;
  out[3] = len & 0xff;
  out.set(payload, 4);
  return out;
}

function writeU16BE(view: DataView, off: number, val: number): void {
  view.setUint16(off, val & 0xffff, false);
}

function writeU32BE(view: DataView, off: number, val: number): void {
  view.setUint32(off, val >>> 0, false);
}

function writeS32BE(view: DataView, off: number, val: number): void {
  view.setInt32(off, val | 0, false);
}

/**
 * Encode ISO/TS 21496-1 binary payload (common denominator 10_000_000 for high precision,
 * fitting comfortably inside signed 32-bit int for values in [-200, +200]).
 */
export function encodeIso21496Metadata(meta: GainMapMetadata): Uint8Array {
  const allSame =
    meta.gainMapMin[0] === meta.gainMapMin[1] &&
    meta.gainMapMin[0] === meta.gainMapMin[2] &&
    meta.gainMapMax[0] === meta.gainMapMax[1] &&
    meta.gainMapMax[0] === meta.gainMapMax[2] &&
    meta.gamma[0] === meta.gamma[1] &&
    meta.gamma[0] === meta.gamma[2] &&
    meta.offsetSdr[0] === meta.offsetSdr[1] &&
    meta.offsetSdr[0] === meta.offsetSdr[2] &&
    meta.offsetHdr[0] === meta.offsetHdr[1] &&
    meta.offsetHdr[0] === meta.offsetHdr[2];

  const channelCount = allSame ? 1 : 3;
  // Use common denominator = 10_000_000 (represents 1e-7 exact as 1/10_000_000,
  // and log2 values up to ±214 within int32!)
  const DENOM = 10_000_000;
  let flags = 0x08; // useCommonDenominator = true
  if (channelCount === 3) flags |= 0x80;
  if (meta.useBaseColorSpace) flags |= 0x40;
  if (meta.backwardDirection) flags |= 0x04;

  const byteLen = 2 + 2 + 1 + 4 + 4 + 4 + channelCount * 20;
  const out = new Uint8Array(byteLen);
  const view = new DataView(out.buffer);
  let pos = 0;

  writeU16BE(view, pos, 0); // min_version
  pos += 2;
  writeU16BE(view, pos, 0); // writer_version
  pos += 2;
  out[pos++] = flags;

  writeU32BE(view, pos, DENOM);
  pos += 4;
  writeU32BE(view, pos, Math.max(0, Math.round(meta.hdrCapacityMin * DENOM)));
  pos += 4;
  writeU32BE(view, pos, Math.max(0, Math.round(meta.hdrCapacityMax * DENOM)));
  pos += 4;

  for (let c = 0; c < channelCount; c++) {
    writeS32BE(view, pos, Math.round(meta.gainMapMin[c] * DENOM));
    pos += 4;
    writeS32BE(view, pos, Math.round(meta.gainMapMax[c] * DENOM));
    pos += 4;
    writeU32BE(view, pos, Math.max(1, Math.round(meta.gamma[c] * DENOM)));
    pos += 4;
    writeS32BE(view, pos, Math.round(meta.offsetSdr[c] * DENOM));
    pos += 4;
    writeS32BE(view, pos, Math.round(meta.offsetHdr[c] * DENOM));
    pos += 4;
  }

  return out;
}

function generatePrimaryXmp(secondaryImageLength: number): string {
  return (
    `<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 5.1.2">\n` +
    `  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">\n` +
    `    <rdf:Description xmlns:Container="http://ns.google.com/photos/1.0/container/" xmlns:Item="http://ns.google.com/photos/1.0/container/item/" xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0">\n` +
    `      <Container:Directory>\n` +
    `        <rdf:Seq>\n` +
    `          <rdf:li rdf:parseType="Resource">\n` +
    `            <Container:Item Item:Semantic="Primary" Item:Mime="image/jpeg"/>\n` +
    `          </rdf:li>\n` +
    `          <rdf:li rdf:parseType="Resource">\n` +
    `            <Container:Item Item:Semantic="GainMap" Item:Mime="image/jpeg" Item:Length="${secondaryImageLength}"/>\n` +
    `          </rdf:li>\n` +
    `        </rdf:Seq>\n` +
    `      </Container:Directory>\n` +
    `    </rdf:Description>\n` +
    `  </rdf:RDF>\n` +
    `</x:xmpmeta>\n`
  );
}

function fmtFloat(v: number): string {
  // Clean compact decimal representation without trailing noise
  if (Math.abs(v) < 1e-12) return "0";
  return Number(v.toPrecision(7)).toString();
}

function generateSecondaryXmp(meta: GainMapMetadata): string {
  return (
    `<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 5.1.2">\n` +
    `  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">\n` +
    `    <rdf:Description rdf:about="" xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0" hdrgm:GainMapMin="${fmtFloat(meta.gainMapMin[0])}" hdrgm:GainMapMax="${fmtFloat(meta.gainMapMax[0])}" hdrgm:Gamma="${fmtFloat(meta.gamma[0])}" hdrgm:OffsetSDR="${fmtFloat(meta.offsetSdr[0])}" hdrgm:OffsetHDR="${fmtFloat(meta.offsetHdr[0])}" hdrgm:HDRCapacityMin="${fmtFloat(meta.hdrCapacityMin)}" hdrgm:HDRCapacityMax="${fmtFloat(meta.hdrCapacityMax)}" hdrgm:BaseRenditionIsHDR="False"/>\n` +
    `  </rdf:RDF>\n` +
    `</x:xmpmeta>\n`
  );
}

/**
 * Generate MPF APP2 payload (exact big-endian layout matching libultrahdr/multipictureformat.cpp).
 */
export function generateMpfPayload(
  primaryImageSize: number,
  secondaryImageSize: number,
  secondaryImageOffset: number,
): Uint8Array {
  // 4 ("MPF\0") + 4 (endian) + 4 (ifd offset) + 2 (tag count) + 3*12 (tags) + 4 (attr ifd) + 2*16 (entries) = 86 bytes
  const out = new Uint8Array(86);
  const view = new DataView(out.buffer);
  let pos = 0;

  // Signature "MPF\0"
  out[pos++] = 0x4d;
  out[pos++] = 0x50;
  out[pos++] = 0x46;
  out[pos++] = 0x00;
  // Big-endian TIFF header "MM\0*"
  out[pos++] = 0x4d;
  out[pos++] = 0x4d;
  out[pos++] = 0x00;
  out[pos++] = 0x2a;
  // Index IFD offset = 8 (relative to TIFF header)
  writeU32BE(view, pos, 8);
  pos += 4;
  // Tag count = 3
  writeU16BE(view, pos, 3);
  pos += 2;
  // Tag 1: Version 0xB000, UNDEFINED(7), count 4, "0100"
  writeU16BE(view, pos, 0xb000);
  writeU16BE(view, pos + 2, 7);
  writeU32BE(view, pos + 4, 4);
  out[pos + 8] = 0x30;
  out[pos + 9] = 0x31;
  out[pos + 10] = 0x30;
  out[pos + 11] = 0x30;
  pos += 12;
  // Tag 2: Number of images 0xB001, LONG(4), count 1, value 2
  writeU16BE(view, pos, 0xb001);
  writeU16BE(view, pos + 2, 4);
  writeU32BE(view, pos + 4, 1);
  writeU32BE(view, pos + 8, 2);
  pos += 12;
  // Tag 3: MP Entry 0xB002, UNDEFINED(7), count 32, offset = 50 (relative to TIFF header)
  writeU16BE(view, pos, 0xb002);
  writeU16BE(view, pos + 2, 7);
  writeU32BE(view, pos + 4, 32);
  writeU32BE(view, pos + 8, 50);
  pos += 12;
  // Attribute IFD offset = 0
  writeU32BE(view, pos, 0);
  pos += 4;
  // Entry 0 (Primary): attribute = 0x030000 (Baseline MP Primary, JPEG), size, offset = 0
  writeU32BE(view, pos, 0x030000);
  writeU32BE(view, pos + 4, primaryImageSize);
  writeU32BE(view, pos + 8, 0);
  writeU16BE(view, pos + 12, 0);
  writeU16BE(view, pos + 14, 0);
  pos += 16;
  // Entry 1 (Secondary GainMap): attribute = 0x000000 (Undefined, JPEG), size, offset
  writeU32BE(view, pos, 0x000000);
  writeU32BE(view, pos + 4, secondaryImageSize);
  writeU32BE(view, pos + 8, secondaryImageOffset);
  writeU16BE(view, pos + 12, 0);
  writeU16BE(view, pos + 14, 0);

  return out;
}

/**
 * Losslessly mux the original SDR JPEG bitstream with a freshly encoded GainMap JPEG
 * and full XMP + ISO 21496-1 + MPF metadata.
 */
export function muxUltraHdrJpeg(
  sdrBytes: Uint8Array,
  sdrParsed: ParsedJpegImage,
  gainMapJpegBytes: Uint8Array,
  meta: GainMapMetadata,
): Uint8Array {
  if (sdrParsed.sosOffset < 0) {
    throw new Error("SDR JPEG is missing SOS marker");
  }
  const gmParsed = parseJpegImage(gainMapJpegBytes, 0);
  if (!gmParsed || gmParsed.sosOffset < 0) {
    throw new Error("Encoded gain map is not a valid JPEG");
  }

  // 1. Build secondary (GainMap) JPEG with APP1 XMP + APP2 ISO 21496-1 right after SOI
  const xmpSecPayload = concatBytes([
    textEncoder.encode(XMP_NAMESPACE),
    textEncoder.encode(generateSecondaryXmp(meta)),
  ]);
  const xmpSecSeg = makeAppSegment(0xe1, xmpSecPayload);

  const isoSecPayload = concatBytes([
    textEncoder.encode(ISO_NAMESPACE),
    encodeIso21496Metadata(meta),
  ]);
  const isoSecSeg = makeAppSegment(0xe2, isoSecPayload);

  const secondaryParts: Uint8Array[] = [
    new Uint8Array([0xff, 0xd8]),
    xmpSecSeg,
    isoSecSeg,
    // Keep everything after SOI from the encoded gain map JPEG up to its EOI
    gainMapJpegBytes.subarray(2, gmParsed.end),
  ];
  const secondaryImage = concatBytes(secondaryParts);

  // 2. Build primary (SDR) JPEG preserving original scan data, DQT, SOF, DHT, EXIF, ICC, APP14
  const primaryPrefix: Uint8Array[] = [new Uint8Array([0xff, 0xd8])];

  // APP0 (JFIF) must come first if present
  const app0Seg = sdrParsed.segments.find((s) => s.marker === 0xe0);
  if (app0Seg) {
    primaryPrefix.push(
      sdrBytes.subarray(app0Seg.offset, app0Seg.offset + app0Seg.totalLength),
    );
  }

  // Original EXIF
  if (sdrParsed.exifPayload) {
    primaryPrefix.push(makeAppSegment(0xe1, sdrParsed.exifPayload));
  }

  // UltraHDR Primary XMP (GContainer Directory)
  const xmpPriPayload = concatBytes([
    textEncoder.encode(XMP_NAMESPACE),
    textEncoder.encode(generatePrimaryXmp(secondaryImage.length)),
  ]);
  primaryPrefix.push(makeAppSegment(0xe1, xmpPriPayload));

  // Original ICC chunks
  for (const iccChunk of sdrParsed.iccChunks) {
    primaryPrefix.push(makeAppSegment(0xe2, iccChunk));
  }

  // Primary ISO 21496-1 version-only marker (min_version=0, writer_version=0)
  const isoPriPayload = concatBytes([
    textEncoder.encode(ISO_NAMESPACE),
    new Uint8Array([0, 0, 0, 0]),
  ]);
  primaryPrefix.push(makeAppSegment(0xe2, isoPriPayload));

  // Non-APP segments (DQT, SOF, DHT, DRI, COM) + Adobe APP14 (0xEE) before SOS
  for (const seg of sdrParsed.segments) {
    if (seg.marker >= 0xe0 && seg.marker <= 0xef && seg.marker !== 0xee) {
      continue;
    }
    primaryPrefix.push(
      sdrBytes.subarray(seg.offset, seg.offset + seg.totalLength),
    );
  }

  const primaryBeforeMpf = concatBytes(primaryPrefix);
  const primaryScanTail = sdrBytes.subarray(sdrParsed.sosOffset, sdrParsed.end);

  // MPF APP2 segment = 2 (FF E2) + 2 (length = 88) + 86 (payload) = 90 bytes
  const mpfSegTotalLen = 90;
  const primaryImageSize =
    primaryBeforeMpf.length + mpfSegTotalLen + primaryScanTail.length;
  // Secondary offset relative to MPF TIFF header (= primaryBeforeMpf.length + 8)
  const secondaryOffset = primaryImageSize - primaryBeforeMpf.length - 8;
  const mpfSeg = makeAppSegment(
    0xe2,
    generateMpfPayload(
      primaryImageSize,
      secondaryImage.length,
      secondaryOffset,
    ),
  );

  return concatBytes([
    primaryBeforeMpf,
    mpfSeg,
    primaryScanTail,
    secondaryImage,
  ]);
}

export interface QuickJpegInfo {
  width: number;
  height: number;
  fileSize: number;
  subsampling: string;
  gamut: ColorGamut | null;
  hasGainMap: boolean;
  /** True when the file is an HDR input (UltraHDR GainMap JPEG or PQ/HLG/Linear PNG/JXL). */
  isHdr?: boolean;
  /** Present when the image is a non-JPEG container ("png" | "jxl"). */
  hdrContainer?: "png" | "jxl";
  /** Transfer function when probed from PNG/JXL. */
  hdrTransfer?: "pq" | "hlg" | "linear" | "srgb";
  /** Bit depth per channel when probed from PNG/JXL. */
  bitDepth?: number;
  /** Nominal peak brightness in nits when signaled. */
  nominalPeakNits?: number;
  originalDocumentId: string | null;
}

const DOC_ID_ATTR_RE = /OriginalDocumentID\s*=\s*["']([^"']+)["']/i;
const DOC_ID_ELEM_RE =
  /<[^>]*OriginalDocumentID[^>]*>\s*([^<\s][^<]*?)\s*<\/[^>]*OriginalDocumentID>/i;

/**
 * Extract Adobe Lightroom / XMP `OriginalDocumentID` from raw XMP XML text.
 */
export function extractOriginalDocumentIdFromXmp(xmp: string): string | null {
  const attrMatch = DOC_ID_ATTR_RE.exec(xmp);
  if (attrMatch && attrMatch[1].trim()) {
    return attrMatch[1].trim();
  }
  const elemMatch = DOC_ID_ELEM_RE.exec(xmp);
  if (elemMatch && elemMatch[1].trim()) {
    return elemMatch[1].trim();
  }
  return null;
}

function decodeSubsamplingFromSof(payload: Uint8Array): string {
  if (payload.length < 6) return "unknown";
  const numComp = payload[5];
  if (numComp === 1) return "4:0:0";
  if (numComp < 3 || payload.length < 6 + numComp * 3) return "unknown";
  const ySampling = payload[7];
  const cbSampling = payload[10];
  const crSampling = payload[13];
  const yH = (ySampling >> 4) & 0x0f;
  const yV = ySampling & 0x0f;
  const cbH = (cbSampling >> 4) & 0x0f;
  const cbV = cbSampling & 0x0f;
  const crH = (crSampling >> 4) & 0x0f;
  const crV = crSampling & 0x0f;
  if (cbH !== crH || cbV !== crV || cbH === 0 || cbV === 0) return "unknown";
  const hRatio = yH / cbH;
  const vRatio = yV / cbV;
  if (hRatio === 1 && vRatio === 1) return "4:4:4";
  if (hRatio === 2 && vRatio === 1) return "4:2:2";
  if (hRatio === 2 && vRatio === 2) return "4:2:0";
  if (hRatio === 1 && vRatio === 2) return "4:4:0";
  return `${yH}x${yV}`;
}

/**
 * Fast header-only JPEG inspection (safe on a 256 KB prefix slice).
 * Stops at SOS so large 30–60 MP folders can be scanned with minimal RAM.
 * Returns `null` if the header wasn't complete within `bytes` (caller can fall back to full file).
 */
export function inspectJpegHeaderQuick(
  bytes: Uint8Array,
  fullFileSize: number,
): QuickJpegInfo | null {
  if (bytes.length < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) {
    return null;
  }

  let pos = 2;
  let width = 0;
  let height = 0;
  let subsampling = "unknown";
  let hasGainMap = false;
  let originalDocumentId: string | null = null;
  let reachedSos = false;
  const iccChunks: Array<{ seq: number; data: Uint8Array }> = [];

  while (pos + 2 <= bytes.length) {
    if (bytes[pos] !== 0xff) {
      return null;
    }
    while (pos < bytes.length && bytes[pos] === 0xff) pos++;
    if (pos >= bytes.length) break;
    const marker = bytes[pos++];

    if (marker === 0xd9) break; // EOI
    if (marker === 0xda) {
      reachedSos = true;
      break;
    }
    if ((marker >= 0xd0 && marker <= 0xd7) || marker === 0x01) {
      continue;
    }

    if (pos + 2 > bytes.length) break;
    const segLen = readU16BE(bytes, pos);
    if (segLen < 2 || pos + segLen > bytes.length) {
      // Truncated within prefix slice
      break;
    }
    const payload = bytes.subarray(pos + 2, pos + segLen);
    pos += segLen;

    // SOF0 / SOF1 / SOF2
    if (
      (marker === 0xc0 || marker === 0xc1 || marker === 0xc2) &&
      payload.length >= 6
    ) {
      height = readU16BE(payload, 1);
      width = readU16BE(payload, 3);
      subsampling = decodeSubsamplingFromSof(payload);
    } else if (marker === 0xe1 && startsWithAscii(payload, XMP_NAMESPACE)) {
      const xmp = textDecoder.decode(payload.subarray(XMP_NAMESPACE.length));
      if (!originalDocumentId) {
        originalDocumentId = extractOriginalDocumentIdFromXmp(xmp);
      }
      if (
        xmp.includes("hdrgm:Version") ||
        xmp.includes('Semantic="GainMap"') ||
        xmp.includes("Semantic='GainMap'") ||
        xmp.includes("GainMap</")
      ) {
        hasGainMap = true;
      }
    } else if (marker === 0xe2) {
      if (startsWithAscii(payload, ISO_NAMESPACE)) {
        hasGainMap = true;
      } else if (startsWithAscii(payload, MPF_SIGNATURE)) {
        // MPF with multiple images typically indicates an embedded GainMap / secondary image
        hasGainMap = true;
      } else if (
        startsWithAscii(payload, ICC_SIGNATURE) &&
        payload.length > ICC_SIGNATURE.length + 2
      ) {
        const seq = payload[ICC_SIGNATURE.length];
        iccChunks.push({
          seq,
          data: payload.subarray(ICC_SIGNATURE.length + 2),
        });
      }
    }
  }

  if (!reachedSos || width === 0 || height === 0) {
    return null;
  }

  let iccProfile: Uint8Array | null = null;
  if (iccChunks.length > 0) {
    iccChunks.sort((a, b) => a.seq - b.seq);
    iccProfile = concatBytes(iccChunks.map((c) => c.data));
  }

  return {
    width,
    height,
    fileSize: fullFileSize,
    subsampling,
    gamut: detectIccColorGamut(iccProfile),
    hasGainMap,
    isHdr: hasGainMap,
    originalDocumentId,
  };
}
