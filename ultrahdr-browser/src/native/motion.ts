// Pure TypeScript Motion Photo (v2 GCamera + GContainer) muxer.
// Supports both plain JPEG + MP4 and UltraHDR (GainMap + MPF) JPEG + MP4,
// matching ultrahdr-bake/src/motion.rs without requiring WASI.

import {
  type JpegSegment,
  generateMpfPayload,
  makeAppSegment,
  parseJpegImage,
  parseUltraHdrJpeg,
} from "./jpeg";

const XMP_NAMESPACE = "http://ns.adobe.com/xap/1.0/\0";
const MPF_SIGNATURE = "MPF\0";
const textEncoder = new TextEncoder();

function startsWithAscii(bytes: Uint8Array, prefix: string): boolean {
  if (bytes.length < prefix.length) return false;
  for (let i = 0; i < prefix.length; i++) {
    if (bytes[i] !== prefix.charCodeAt(i)) return false;
  }
  return true;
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

function detectMediaKind(
  name: string,
  bytes: Uint8Array,
): "jpeg" | "mp4" | "unknown" {
  const ext = name.split(".").pop()?.toLowerCase();
  if (ext === "jpg" || ext === "jpeg") return "jpeg";
  if (ext === "mp4" || ext === "m4v" || ext === "mov" || ext === "qt") {
    return "mp4";
  }
  if (
    bytes.length >= 3 &&
    bytes[0] === 0xff &&
    bytes[1] === 0xd8 &&
    bytes[2] === 0xff
  ) {
    return "jpeg";
  }
  if (
    bytes.length >= 8 &&
    bytes[4] === 0x66 &&
    bytes[5] === 0x74 &&
    bytes[6] === 0x79 &&
    bytes[7] === 0x70
  ) {
    return "mp4";
  }
  return "unknown";
}

function buildMotionDescriptionXml(
  primaryLen: number,
  gainMapLen: number | null,
  videoLen: number,
  timestampUs: number,
): string {
  const items: string[] = [
    `      <rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="image/jpeg" Item:Semantic="Primary" Item:Length="${primaryLen}" Item:Padding="0"/></rdf:li>`,
  ];
  if (gainMapLen !== null) {
    items.push(
      `      <rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="image/jpeg" Item:Semantic="GainMap" Item:Length="${gainMapLen}" Item:Padding="0"/></rdf:li>`,
    );
  }
  items.push(
    `      <rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="video/mp4" Item:Semantic="MotionPhoto" Item:Length="${videoLen}" Item:Padding="0"/></rdf:li>`,
  );

  return (
    `  <rdf:Description xmlns:GCamera="http://ns.google.com/photos/1.0/camera/" xmlns:Container="http://ns.google.com/photos/1.0/container/" xmlns:Item="http://ns.google.com/photos/1.0/container/item/" GCamera:MotionPhoto="1" GCamera:MotionPhotoVersion="1" GCamera:MotionPhotoPresentationTimestampUs="${timestampUs}">\n` +
    `    <Container:Directory>\n` +
    `      <rdf:Seq>\n` +
    `${items.join("\n")}\n` +
    `      </rdf:Seq>\n` +
    `    </Container:Directory>\n` +
    `  </rdf:Description>\n`
  );
}

function buildMotionXmp(
  existingXmp: string | null,
  primaryLen: number,
  gainMapLen: number | null,
  videoLen: number,
  timestampUs: number,
): Uint8Array {
  const desc = buildMotionDescriptionXml(
    primaryLen,
    gainMapLen,
    videoLen,
    timestampUs,
  );
  if (existingXmp && existingXmp.includes("</rdf:RDF>")) {
    // Strip any existing Container:Directory block and inject Motion Photo description before </rdf:RDF>
    const stripped = existingXmp.replace(
      /<Container:Directory[\s\S]*?<\/Container:Directory>/g,
      "",
    );
    const merged = stripped.replace("</rdf:RDF>", `${desc}</rdf:RDF>`);
    return textEncoder.encode(merged);
  }

  const fresh =
    `<x:xmpmeta xmlns:x="adobe:ns:meta/">\n` +
    `<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">\n` +
    `${desc}` +
    `</rdf:RDF>\n` +
    `</x:xmpmeta>\n`;
  return textEncoder.encode(fresh);
}

/**
 * Rebuild primary JPEG with updated XMP (and updated MPF offsets if UltraHDR),
 * keeping all original entropy scan bytes, EXIF, ICC, DQT, SOF, DHT untouched.
 */
function rebuildPrimaryWithMotionXmp(
  photoBytes: Uint8Array,
  primaryEnd: number,
  sosOffset: number,
  segments: JpegSegment[],
  existingXmp: string | null,
  gainMapLen: number | null,
  videoLen: number,
  timestampUs: number,
): Uint8Array {
  // Separate segments into: before-XMP (APP0 + EXIF APP1), after-XMP-before-MPF, and MPF
  const keptBeforeXmp: Uint8Array[] = [];
  const keptAfterXmp: Uint8Array[] = [];
  let hasMpf = false;
  let mpfIdxInAfter = -1;

  let passedApp01 = false;
  for (const seg of segments) {
    // Drop existing XMP APP1 segments (will be replaced)
    if (seg.marker === 0xe1 && startsWithAscii(seg.payload, XMP_NAMESPACE)) {
      continue;
    }
    const raw = photoBytes.subarray(seg.offset, seg.offset + seg.totalLength);
    if (!passedApp01 && (seg.marker === 0xe0 || seg.marker === 0xe1)) {
      keptBeforeXmp.push(raw);
      continue;
    }
    passedApp01 = true;

    if (
      gainMapLen !== null &&
      !hasMpf &&
      seg.marker === 0xe2 &&
      startsWithAscii(seg.payload, MPF_SIGNATURE)
    ) {
      hasMpf = true;
      mpfIdxInAfter = keptAfterXmp.length;
      // Placeholder 90-byte MPF APP2 segment (fixed size)
      keptAfterXmp.push(new Uint8Array(90));
    } else {
      keptAfterXmp.push(raw);
    }
  }

  // If UltraHDR had no MPF marker in primary (rare), append one right before SOS
  if (gainMapLen !== null && !hasMpf) {
    mpfIdxInAfter = keptAfterXmp.length;
    keptAfterXmp.push(new Uint8Array(90));
  }

  const scanTail = photoBytes.subarray(sosOffset, primaryEnd);
  const fixedBeforeXmpLen =
    2 + keptBeforeXmp.reduce((acc, b) => acc + b.length, 0);
  const fixedAfterXmpLen =
    keptAfterXmp.reduce((acc, b) => acc + b.length, 0) + scanTail.length;

  // Iteratively stabilize primaryLen (digit count of primaryLen inside XMP can change by 1)
  let primaryLen = primaryEnd;
  let xmpSeg: Uint8Array = new Uint8Array(0);
  for (let i = 0; i < 4; i++) {
    const xmpBody = buildMotionXmp(
      existingXmp,
      primaryLen,
      gainMapLen,
      videoLen,
      timestampUs,
    );
    xmpSeg = makeAppSegment(
      0xe1,
      concatBytes([textEncoder.encode(XMP_NAMESPACE), xmpBody]),
    );
    const nextPrimaryLen = fixedBeforeXmpLen + xmpSeg.length + fixedAfterXmpLen;
    if (nextPrimaryLen === primaryLen) break;
    primaryLen = nextPrimaryLen;
  }

  // Patch MPF payload with exact primaryLen and secondary offset relative to MPF TIFF header
  if (gainMapLen !== null && mpfIdxInAfter >= 0) {
    let mpfOffsetInPrimary = fixedBeforeXmpLen + xmpSeg.length;
    for (let i = 0; i < mpfIdxInAfter; i++) {
      mpfOffsetInPrimary += keptAfterXmp[i].length;
    }
    // TIFF header starts at mpfOffsetInPrimary + 2 (FF E2) + 2 (len) + 4 ("MPF\0")
    const tiffBase = mpfOffsetInPrimary + 8;
    const secondaryOffset = primaryLen - tiffBase;
    keptAfterXmp[mpfIdxInAfter] = makeAppSegment(
      0xe2,
      generateMpfPayload(primaryLen, gainMapLen, secondaryOffset),
    );
  }

  return concatBytes([
    new Uint8Array([0xff, 0xd8]),
    ...keptBeforeXmp,
    xmpSeg,
    ...keptAfterXmp,
    scanTail,
  ]);
}

export function buildMotionPhotoNative(
  fileA: { name: string; bytes: Uint8Array },
  fileB: { name: string; bytes: Uint8Array },
  timestampUs: number,
  log: (line: string) => void,
): Uint8Array {
  const kindA = detectMediaKind(fileA.name, fileA.bytes);
  const kindB = detectMediaKind(fileB.name, fileB.bytes);

  let photoBytes: Uint8Array;
  let videoBytes: Uint8Array;
  if (kindA === "jpeg" && kindB === "mp4") {
    photoBytes = fileA.bytes;
    videoBytes = fileB.bytes;
  } else if (kindA === "mp4" && kindB === "jpeg") {
    photoBytes = fileB.bytes;
    videoBytes = fileA.bytes;
  } else {
    throw new Error(
      "Need one JPEG photo and one MP4/MOV video to assemble a Motion Photo.",
    );
  }

  const ts = Math.max(0, Math.floor(timestampUs));
  const uhdr = parseUltraHdrJpeg(photoBytes);

  if (uhdr) {
    const existingXmp = uhdr.primary.xmpStrings[0] ?? null;
    const gainMapBytes = uhdr.gainMapBytes;
    const newPrimary = rebuildPrimaryWithMotionXmp(
      photoBytes,
      uhdr.primary.end,
      uhdr.primary.sosOffset,
      uhdr.primary.segments,
      existingXmp,
      gainMapBytes.length,
      videoBytes.length,
      ts,
    );
    const out = concatBytes([newPrimary, gainMapBytes, videoBytes]);
    log(
      `Wrote UltraHDR Motion Photo (primary ${newPrimary.length} bytes, gain map ${gainMapBytes.length} bytes, video ${videoBytes.length} bytes, offset ${newPrimary.length + gainMapBytes.length})`,
    );
    return out;
  }

  const parsed = parseJpegImage(photoBytes, 0);
  if (!parsed || parsed.sosOffset < 0) {
    throw new Error("Photo input is not a valid JPEG.");
  }
  const existingXmp = parsed.xmpStrings[0] ?? null;
  const newPrimary = rebuildPrimaryWithMotionXmp(
    photoBytes,
    parsed.end,
    parsed.sosOffset,
    parsed.segments,
    existingXmp,
    null,
    videoBytes.length,
    ts,
  );
  const out = concatBytes([newPrimary, videoBytes]);
  log(
    `Wrote Motion Photo (JPEG ${newPrimary.length} bytes, video ${videoBytes.length} bytes, offset ${newPrimary.length})`,
  );
  return out;
}
