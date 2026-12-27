// Lazy WebAssembly loader for pure-Rust 16-bit PNG (PQ/HLG/Linear) and JPEG XL (.jxl)
// HDR probing and linear-light RGBA16F decoding, backed by `ultrahdr-hdr-io`.

import type { ColorGamut } from "./jpeg";
import initHdrWasm, {
  decode_hdr_linear_f16,
  probe_hdr_image,
  type InitOutput,
} from "./hdr-wasm-pkg/ultrahdr_hdr_wasm";
import hdrWasmUrl from "./hdr-wasm-pkg/ultrahdr_hdr_wasm_bg.wasm?url";

export type ExternalHdrContainer = "png" | "jxl";
export type ExternalHdrTransfer = "pq" | "hlg" | "linear" | "srgb";

export interface ProbedExternalHdr {
  container: ExternalHdrContainer;
  width: number;
  height: number;
  bitDepth: number;
  gamut: ColorGamut;
  transfer: ExternalHdrTransfer;
  isHdr: boolean;
  nominalPeakNits: number;
  originalDocumentId: string | null;
}

export interface DecodedExternalHdrF16 {
  container: ExternalHdrContainer;
  width: number;
  height: number;
  gamut: ColorGamut;
  transfer: ExternalHdrTransfer;
  measuredPeakNits: number;
  rgbaF16: Uint16Array;
}

let wasmInitPromise: Promise<InitOutput> | null = null;

function ensureHdrWasm(): Promise<InitOutput> {
  if (!wasmInitPromise) {
    wasmInitPromise = initHdrWasm({ module_or_path: hdrWasmUrl }).catch(
      (err) => {
        wasmInitPromise = null;
        throw err;
      },
    );
  }
  return wasmInitPromise;
}

function parseContainer(raw: string): ExternalHdrContainer {
  return raw === "jxl" ? "jxl" : "png";
}

function parseGamut(raw: string): ColorGamut {
  if (raw === "bt2020") return "bt2020";
  if (raw === "p3") return "p3";
  return "srgb";
}

function parseTransfer(raw: string): ExternalHdrTransfer {
  if (raw === "pq") return "pq";
  if (raw === "hlg") return "hlg";
  if (raw === "linear") return "linear";
  return "srgb";
}

/**
 * Fast pure-TS magic-byte check for PNG and JPEG XL (naked codestream or ISOBMFF container).
 * Ensures JPEG-only workflows never touch or download the HDR WASM module.
 */
export function detectExternalHdrContainer(
  bytes: Uint8Array,
): ExternalHdrContainer | null {
  // PNG: 89 50 4E 47 0D 0A 1A 0A
  if (
    bytes.length >= 8 &&
    bytes[0] === 0x89 &&
    bytes[1] === 0x50 &&
    bytes[2] === 0x4e &&
    bytes[3] === 0x47 &&
    bytes[4] === 0x0d &&
    bytes[5] === 0x0a &&
    bytes[6] === 0x1a &&
    bytes[7] === 0x0a
  ) {
    return "png";
  }
  // JXL naked codestream: FF 0A
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0x0a) {
    return "jxl";
  }
  // JXL ISOBMFF container: 00 00 00 0C 4A 58 4C 20 0D 0A 87 0A
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x00 &&
    bytes[1] === 0x00 &&
    bytes[2] === 0x00 &&
    bytes[3] === 0x0c &&
    bytes[4] === 0x4a &&
    bytes[5] === 0x58 &&
    bytes[6] === 0x4c &&
    bytes[7] === 0x20 &&
    bytes[8] === 0x0d &&
    bytes[9] === 0x0a &&
    bytes[10] === 0x87 &&
    bytes[11] === 0x0a
  ) {
    return "jxl";
  }
  return null;
}

/**
 * Compact display badge for an external HDR container + transfer (e.g. "PNG · PQ", "JXL · HLG").
 */
export function externalHdrBadge(
  container: ExternalHdrContainer,
  transfer: ExternalHdrTransfer,
): string {
  const cLabel = container === "jxl" ? "JXL" : "PNG";
  const tLabel =
    transfer === "pq"
      ? "PQ"
      : transfer === "hlg"
        ? "HLG"
        : transfer === "linear"
          ? "Linear"
          : "sRGB";
  return `${cLabel} · ${tLabel}`;
}

/**
 * Probe PNG or JPEG XL header metadata (dimensions, bit depth, gamut, transfer, XMP OriginalDocumentID)
 * without decoding full pixel data.
 */
export async function probeExternalHdr(
  bytes: Uint8Array,
): Promise<ProbedExternalHdr> {
  await ensureHdrWasm();
  const probed = probe_hdr_image(bytes);
  try {
    return {
      container: parseContainer(probed.container),
      width: probed.width,
      height: probed.height,
      bitDepth: probed.bit_depth,
      gamut: parseGamut(probed.gamut),
      transfer: parseTransfer(probed.transfer),
      isHdr: probed.is_hdr,
      nominalPeakNits: probed.nominal_peak_nits,
      originalDocumentId: probed.original_doc_id ?? null,
    };
  } finally {
    probed.free();
  }
}

/**
 * Decode a PNG or JPEG XL HDR image into linear-light IEEE-754 binary16 RGBA quads (`1.0 == 203 nits`),
 * ready for direct upload to WebGL2 `gl.RGBA16F / gl.HALF_FLOAT`.
 */
export async function decodeExternalHdrF16(
  bytes: Uint8Array,
): Promise<DecodedExternalHdrF16> {
  await ensureHdrWasm();
  const decoded = decode_hdr_linear_f16(bytes);
  try {
    const container = parseContainer(decoded.container);
    const width = decoded.width;
    const height = decoded.height;
    const gamut = parseGamut(decoded.gamut);
    const transfer = parseTransfer(decoded.transfer);
    const measuredPeakNits = decoded.measured_peak_nits;
    const rgbaF16 = decoded.take_rgba_f16();
    return {
      container,
      width,
      height,
      gamut,
      transfer,
      measuredPeakNits,
      rgbaF16,
    };
  } finally {
    decoded.free();
  }
}
