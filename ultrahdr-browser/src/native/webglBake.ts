// Browser-native WebGL2 + createImageBitmap UltraHDR GainMap baker.
// Uses the browser's native multi-threaded SIMD JPEG decoder (createImageBitmap)
// and a persistent WebGL2 context with:
// - Background pre-decoding & GainMap canvas caching (0 ms decode / 0 ms GPU on Q tweaks)
// - Automatic tiled WebGL2 execution + 2D OffscreenCanvas stitching whenever the GainMap
//   exceeds TILE_MAX (4096) or GPU MAX_TEXTURE_SIZE, keeping peak VRAM under ~200 MB even
//   for 60MP full-res photos and ultra-wide panoramas.

import {
  type ColorGamut,
  type GainMapMetadata,
  type ParsedJpegImage,
  type ParsedUltraHdr,
  createDecodeBlobWithoutExif,
  detectIccColorGamut,
  gamutLabel,
  muxUltraHdrJpeg,
  parseJpegImage,
  parseUltraHdrJpeg,
} from "./jpeg";

export class NativeBakeUnsupportedError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "NativeBakeUnsupportedError";
  }
}

export interface NativeBakeOptions {
  gainmapQ: number;
  scale: number;
  multichannel: boolean;
  targetPeak?: number;
  /** Stable identifier for the input pair to enable decode & canvas caching */
  pairKey?: string;
  /** Optional tile size override (mainly for testing); defaults to min(4096, maxTexSize) */
  maxTileSize?: number;
}

const SDR_WHITE_NITS = 203.0;
const GAIN_OFFSET = 1e-7;
const DEFAULT_MAX_TILE_SIZE = 4096;
/** Above 36MP GainMap (e.g. 60MP scale=1), tile automatically to bound GPU VRAM */
const AUTO_TILE_PIXEL_THRESHOLD = 36_000_000;

// Row-major 3x3 gamut conversion matrices matching libultrahdr/lib/src/gainmapmath.cpp
const MAT_IDENTITY = [1, 0, 0, 0, 1, 0, 0, 0, 1];
const MAT_BT709_TO_P3 = [
  0.822462, 0.177537, 0.000001, 0.033194, 0.966807, -0.000001, 0.017083,
  0.072398, 0.91052,
];
const MAT_BT709_TO_BT2020 = [
  0.627404, 0.329282, 0.043314, 0.069097, 0.919541, 0.011362, 0.016392,
  0.088013, 0.895595,
];
const MAT_P3_TO_BT709 = [
  1.22494, -0.22494, 0.0, -0.042057, 1.042057, 0.0, -0.019638, -0.078636,
  1.098274,
];
const MAT_P3_TO_BT2020 = [
  0.753833, 0.198597, 0.04757, 0.045744, 0.941777, 0.012479, -0.00121, 0.017601,
  0.983608,
];
const MAT_BT2020_TO_BT709 = [
  1.660491, -0.587641, -0.07285, -0.124551, 1.1329, -0.008349, -0.018151,
  -0.100579, 1.11873,
];
const MAT_BT2020_TO_P3 = [
  1.343578, -0.282179, -0.061399, -0.065298, 1.075788, -0.01049, 0.002822,
  -0.019598, 1.016777,
];

function gamutMatrixRowMajor(from: ColorGamut, to: ColorGamut): number[] {
  if (from === to) return MAT_IDENTITY;
  if (from === "srgb" && to === "p3") return MAT_BT709_TO_P3;
  if (from === "srgb" && to === "bt2020") return MAT_BT709_TO_BT2020;
  if (from === "p3" && to === "srgb") return MAT_P3_TO_BT709;
  if (from === "p3" && to === "bt2020") return MAT_P3_TO_BT2020;
  if (from === "bt2020" && to === "srgb") return MAT_BT2020_TO_BT709;
  if (from === "bt2020" && to === "p3") return MAT_BT2020_TO_P3;
  return MAT_IDENTITY;
}

function toColumnMajorMat3(rowMajor: number[]): Float32Array {
  return new Float32Array([
    rowMajor[0],
    rowMajor[3],
    rowMajor[6],
    rowMajor[1],
    rowMajor[4],
    rowMajor[7],
    rowMajor[2],
    rowMajor[5],
    rowMajor[8],
  ]);
}

function luminanceWeights(gamut: ColorGamut): [number, number, number] {
  switch (gamut) {
    case "srgb":
      return [0.212639, 0.715169, 0.072192];
    case "p3":
      return [0.2289746, 0.6917385, 0.0792869];
    case "bt2020":
      return [0.2627, 0.677998, 0.059302];
  }
}

const FULLSCREEN_VS = `#version 300 es
precision highp float;
const vec2 POS[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
void main() {
  gl_Position = vec4(POS[gl_VertexID], 0.0, 1.0);
}
`;

// Shared GainMap math for both single-tile Pass 1 and tiled fused Pass 1+2.
const GAIN_MATH_GLSL = `
vec3 srgbToLinear(vec3 c) {
  vec3 lo = c / 12.92;
  vec3 hi = pow((c + 0.055) / 1.055, vec3(2.4));
  return mix(hi, lo, lessThanEqual(c, vec3(0.04045)));
}

float computeGainScalar(float sdrNits, float hdrNits) {
  float g = log2((hdrNits + 1e-7) / (sdrNits + 1e-7));
  if (sdrNits < (2.0 / 255.0)) {
    g = min(g, 2.3);
  }
  return g;
}

vec3 computePixelLogGain(
  vec3 hdrBaseGamma,
  vec3 sdrBaseGamma,
  vec3 gmEncoded,
  vec3 srcMin,
  vec3 srcMax,
  vec3 srcInvGamma,
  vec3 srcOffsetSdr,
  vec3 srcOffsetHdr,
  mat3 hdrToSdr,
  vec3 lumaWeights,
  int multichannel
) {
  vec3 gmLin = pow(clamp(gmEncoded, vec3(0.0), vec3(1.0)), srcInvGamma);
  vec3 logBoost = mix(srcMin, srcMax, gmLin);
  vec3 hdrBaseLin = max(srgbToLinear(hdrBaseGamma), vec3(0.0));
  vec3 hdrLin = max((hdrBaseLin + srcOffsetSdr) * exp2(logBoost) - srcOffsetHdr, vec3(0.0));

  hdrLin = max(hdrToSdr * hdrLin, vec3(0.0));
  vec3 sdrLin = max(srgbToLinear(sdrBaseGamma), vec3(0.0));

  vec3 hdrNits = hdrLin * 203.0;
  vec3 sdrNits = sdrLin * 203.0;

  if (multichannel != 0) {
    return vec3(
      computeGainScalar(sdrNits.r, hdrNits.r),
      computeGainScalar(sdrNits.g, hdrNits.g),
      computeGainScalar(sdrNits.b, hdrNits.b)
    );
  }
  float sdrY = dot(sdrNits, lumaWeights);
  float hdrY = dot(hdrNits, lumaWeights);
  float g = computeGainScalar(sdrY, hdrY);
  return vec3(g);
}
`;

// Pass 1: Compute per-pixel log2 gain into float FBO (supports full image or a tile at uTileOrigin).
const PASS1_FS = `#version 300 es
precision highp float;

uniform sampler2D uHdrBase;
uniform sampler2D uHdrGainMap;
uniform sampler2D uSdrBase;
uniform ivec2 uGmSize;
uniform ivec2 uTileOrigin;
uniform int uGmExact;
uniform vec3 uSrcMin;
uniform vec3 uSrcMax;
uniform vec3 uSrcInvGamma;
uniform vec3 uSrcOffsetSdr;
uniform vec3 uSrcOffsetHdr;
uniform mat3 uHdrToSdr;
uniform vec3 uLumaWeights;
uniform int uMultichannel;

out vec4 outGain;
${GAIN_MATH_GLSL}

void main() {
  ivec2 localCoord = ivec2(gl_FragCoord.xy);
  vec3 hdrBaseGamma = texelFetch(uHdrBase, localCoord, 0).rgb;
  vec3 sdrBaseGamma = texelFetch(uSdrBase, localCoord, 0).rgb;

  vec3 gmEncoded;
  if (uGmExact != 0) {
    gmEncoded = texelFetch(uHdrGainMap, localCoord, 0).rgb;
  } else {
    vec2 uv = (vec2(uTileOrigin + localCoord) + 0.5) / vec2(uGmSize);
    gmEncoded = texture(uHdrGainMap, uv).rgb;
  }

  vec3 g = computePixelLogGain(
    hdrBaseGamma, sdrBaseGamma, gmEncoded,
    uSrcMin, uSrcMax, uSrcInvGamma, uSrcOffsetSdr, uSrcOffsetHdr,
    uHdrToSdr, uLumaWeights, uMultichannel
  );
  outGain = vec4(g, 1.0);
}
`;

// Fused Pass 1+2 for tiled mode: directly emits quantized 8-bit GainMap with Y flipped for 2D canvas blit.
const FUSED_TILE_FS = `#version 300 es
precision highp float;

uniform sampler2D uHdrBase;
uniform sampler2D uHdrGainMap;
uniform sampler2D uSdrBase;
uniform ivec2 uGmSize;
uniform ivec2 uTileOrigin;
uniform int uTileHeight;
uniform int uGmExact;
uniform vec3 uSrcMin;
uniform vec3 uSrcMax;
uniform vec3 uSrcInvGamma;
uniform vec3 uSrcOffsetSdr;
uniform vec3 uSrcOffsetHdr;
uniform mat3 uHdrToSdr;
uniform vec3 uLumaWeights;
uniform int uMultichannel;
uniform vec3 uMinGain;
uniform vec3 uMaxGain;

out vec4 outColor;
${GAIN_MATH_GLSL}

void main() {
  ivec2 dst = ivec2(gl_FragCoord.xy);
  ivec2 localCoord = ivec2(dst.x, uTileHeight - 1 - dst.y);
  vec3 hdrBaseGamma = texelFetch(uHdrBase, localCoord, 0).rgb;
  vec3 sdrBaseGamma = texelFetch(uSdrBase, localCoord, 0).rgb;

  vec3 gmEncoded;
  if (uGmExact != 0) {
    gmEncoded = texelFetch(uHdrGainMap, localCoord, 0).rgb;
  } else {
    vec2 uv = (vec2(uTileOrigin + localCoord) + 0.5) / vec2(uGmSize);
    gmEncoded = texture(uHdrGainMap, uv).rgb;
  }

  vec3 g = computePixelLogGain(
    hdrBaseGamma, sdrBaseGamma, gmEncoded,
    uSrcMin, uSrcMax, uSrcInvGamma, uSrcOffsetSdr, uSrcOffsetHdr,
    uHdrToSdr, uLumaWeights, uMultichannel
  );
  vec3 norm = clamp((g - uMinGain) / (uMaxGain - uMinGain), vec3(0.0), vec3(1.0));
  outColor = vec4(norm, 1.0);
}
`;

// Reduction pass: computes per-channel min (attachment 0) and max (attachment 1) over 4x4 blocks.
const REDUCE_FS = `#version 300 es
precision highp float;

uniform sampler2D uMinTex;
uniform sampler2D uMaxTex;
uniform ivec2 uSrcSize;

layout(location = 0) out vec4 outMin;
layout(location = 1) out vec4 outMax;

void main() {
  ivec2 base = ivec2(gl_FragCoord.xy) * 4;
  vec3 mn = vec3(1e9);
  vec3 mx = vec3(-1e9);
  for (int dy = 0; dy < 4; dy++) {
    int y = min(base.y + dy, uSrcSize.y - 1);
    for (int dx = 0; dx < 4; dx++) {
      int x = min(base.x + dx, uSrcSize.x - 1);
      mn = min(mn, texelFetch(uMinTex, ivec2(x, y), 0).rgb);
      mx = max(mx, texelFetch(uMaxTex, ivec2(x, y), 0).rgb);
    }
  }
  outMin = vec4(mn, 1.0);
  outMax = vec4(mx, 1.0);
}
`;

// Pass 2 (single-tile fast path): Affine-map cached gainTex into 8-bit GainMap and flip Y.
const PASS2_FS = `#version 300 es
precision highp float;

uniform sampler2D uGainTex;
uniform int uHeight;
uniform vec3 uMinGain;
uniform vec3 uMaxGain;

out vec4 outColor;

void main() {
  ivec2 dst = ivec2(gl_FragCoord.xy);
  ivec2 src = ivec2(dst.x, uHeight - 1 - dst.y);
  vec3 g = texelFetch(uGainTex, src, 0).rgb;
  vec3 norm = clamp((g - uMinGain) / (uMaxGain - uMinGain), vec3(0.0), vec3(1.0));
  outColor = vec4(norm, 1.0);
}
`;

function compileShader(
  gl: WebGL2RenderingContext,
  type: number,
  source: string,
): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) throw new Error("Failed to allocate WebGL2 shader");
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader) || "unknown error";
    gl.deleteShader(shader);
    throw new Error(`WebGL2 shader compile failed: ${info}`);
  }
  return shader;
}

function createProgram(
  gl: WebGL2RenderingContext,
  vsSource: string,
  fsSource: string,
): WebGLProgram {
  const vs = compileShader(gl, gl.VERTEX_SHADER, vsSource);
  const fs = compileShader(gl, gl.FRAGMENT_SHADER, fsSource);
  const prog = gl.createProgram();
  if (!prog) {
    gl.deleteShader(vs);
    gl.deleteShader(fs);
    throw new Error("Failed to allocate WebGL2 program");
  }
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    const info = gl.getProgramInfoLog(prog) || "unknown error";
    gl.deleteProgram(prog);
    throw new Error(`WebGL2 program link failed: ${info}`);
  }
  return prog;
}

interface GainUniforms {
  hdrBase: WebGLUniformLocation | null;
  hdrGainMap: WebGLUniformLocation | null;
  sdrBase: WebGLUniformLocation | null;
  gmSize: WebGLUniformLocation | null;
  tileOrigin: WebGLUniformLocation | null;
  gmExact: WebGLUniformLocation | null;
  srcMin: WebGLUniformLocation | null;
  srcMax: WebGLUniformLocation | null;
  srcInvGamma: WebGLUniformLocation | null;
  srcOffsetSdr: WebGLUniformLocation | null;
  srcOffsetHdr: WebGLUniformLocation | null;
  hdrToSdr: WebGLUniformLocation | null;
  lumaWeights: WebGLUniformLocation | null;
  multichannel: WebGLUniformLocation | null;
}

interface CachedGlState {
  canvas: OffscreenCanvas;
  gl: WebGL2RenderingContext;
  maxTexSize: number;
  hasFloat: boolean;
  hasHalfFloat: boolean;
  vao: WebGLVertexArrayObject;
  fbo: WebGLFramebuffer;
  prog1: WebGLProgram;
  progFused: WebGLProgram;
  progReduce: WebGLProgram;
  prog2: WebGLProgram;
  u1: GainUniforms;
  uFused: GainUniforms & {
    tileHeight: WebGLUniformLocation | null;
    minGain: WebGLUniformLocation | null;
    maxGain: WebGLUniformLocation | null;
  };
  uReduce: {
    minTex: WebGLUniformLocation | null;
    maxTex: WebGLUniformLocation | null;
    srcSize: WebGLUniformLocation | null;
  };
  u2: {
    gainTex: WebGLUniformLocation | null;
    height: WebGLUniformLocation | null;
    minGain: WebGLUniformLocation | null;
    maxGain: WebGLUniformLocation | null;
  };
}

interface ParsedPair {
  pairKey: string;
  hdrName: string;
  hdr: ParsedUltraHdr;
  hdrGamut: ColorGamut;
  sdrBytes: Uint8Array;
  sdrParsed: ParsedJpegImage;
  sdrGamut: ColorGamut;
  fullW: number;
  fullH: number;
}

interface DecodedBitmaps {
  scale: number;
  gmW: number;
  gmH: number;
  hdrBaseBmp: ImageBitmap;
  hdrGmBmp: ImageBitmap;
  sdrBaseBmp: ImageBitmap;
}

interface CachedDecodeEntry {
  pairKey: string;
  scale: number;
  generation: number;
  promise: Promise<DecodedBitmaps>;
  resolved: DecodedBitmaps | null;
}

interface CachedRenderedCanvas {
  pairKey: string;
  scale: number;
  multichannel: boolean;
  gmW: number;
  gmH: number;
  minLog2: number;
  maxLog2: number;
  srcTargetPeak: number;
  /** Either the persistent WebGL2 canvas (single-tile) or the stitched 2D OffscreenCanvas (tiled) */
  outputCanvas: OffscreenCanvas;
  usesGlCanvas: boolean;
}

let cachedGl: CachedGlState | null = null;
let cachedPair: ParsedPair | null = null;
let cachedDecode: CachedDecodeEntry | null = null;
let cachedCanvasRender: CachedRenderedCanvas | null = null;
let cacheGeneration = 0;

function closeBitmaps(bmps: DecodedBitmaps | null) {
  if (!bmps) return;
  bmps.hdrBaseBmp.close();
  bmps.hdrGmBmp.close();
  bmps.sdrBaseBmp.close();
}

function dropDecodedCache() {
  cacheGeneration++;
  if (cachedDecode?.resolved) {
    closeBitmaps(cachedDecode.resolved);
  }
  cachedDecode = null;
  cachedCanvasRender = null;
}

/**
 * Release cached input bytes, decoded ImageBitmaps, and rendered GainMap state.
 */
export function clearBakeCacheNative(): void {
  dropDecodedCache();
  cachedPair = null;
}

/**
 * Check whether the given pairKey is already parsed and cached in this worker.
 */
export function hasCachedPairNative(pairKey: string): boolean {
  return cachedPair !== null && cachedPair.pairKey === pairKey;
}

function parseInputPair(
  pairKey: string,
  fileA: { name: string; bytes: Uint8Array },
  fileB: { name: string; bytes: Uint8Array },
): ParsedPair {
  const hdrA = parseUltraHdrJpeg(fileA.bytes);
  const hdrB = parseUltraHdrJpeg(fileB.bytes);
  if (hdrA && hdrB) {
    throw new Error(
      "Both inputs contain UltraHDR gain maps; provide one HDR and one SDR JPEG.",
    );
  }
  if (!hdrA && !hdrB) {
    throw new Error(
      "Could not find ISO 21496-1 or XMP gain map metadata in either input.",
    );
  }

  const hdr = (hdrA ?? hdrB)!;
  const hdrName = hdrA ? fileA.name : fileB.name;
  const sdrBytes = hdrA ? fileB.bytes : fileA.bytes;
  const sdrParsed = parseJpegImage(sdrBytes, 0);
  if (!sdrParsed || sdrParsed.width === 0 || sdrParsed.height === 0) {
    throw new Error("SDR input is not a valid JPEG.");
  }
  if (hdr.metadata.backwardDirection) {
    throw new NativeBakeUnsupportedError(
      "HDR-as-base gain maps are not supported in native mode",
    );
  }

  const fullW = sdrParsed.width;
  const fullH = sdrParsed.height;
  if (hdr.primary.width !== fullW || hdr.primary.height !== fullH) {
    throw new Error(
      `Resolution mismatch: HDR is ${hdr.primary.width}x${hdr.primary.height}, SDR is ${fullW}x${fullH}`,
    );
  }

  const hdrGamut: ColorGamut = hdr.gamut ?? "p3";
  const sdrGamut: ColorGamut =
    detectIccColorGamut(sdrParsed.iccProfile) ?? "p3";

  return {
    pairKey,
    hdrName,
    hdr,
    hdrGamut,
    sdrBytes,
    sdrParsed,
    sdrGamut,
    fullW,
    fullH,
  };
}

function getOrStartDecode(
  pair: ParsedPair,
  scale: number,
): { entry: CachedDecodeEntry; cacheHit: boolean } {
  if (
    cachedDecode &&
    cachedDecode.pairKey === pair.pairKey &&
    cachedDecode.scale === scale
  ) {
    return { entry: cachedDecode, cacheHit: true };
  }

  dropDecodedCache();
  const gen = cacheGeneration;
  const gmW = Math.max(1, Math.floor(pair.fullW / scale));
  const gmH = Math.max(1, Math.floor(pair.fullH / scale));

  const baseDecodeOpts: ImageBitmapOptions =
    scale > 1
      ? {
          colorSpaceConversion: "none",
          premultiplyAlpha: "none",
          resizeWidth: gmW,
          resizeHeight: gmH,
          resizeQuality: "low",
        }
      : {
          colorSpaceConversion: "none",
          premultiplyAlpha: "none",
        };

  const shouldResizeSrcGm =
    pair.hdr.gainMap.width > gmW || pair.hdr.gainMap.height > gmH;
  const gmDecodeOpts: ImageBitmapOptions = shouldResizeSrcGm
    ? {
        colorSpaceConversion: "none",
        premultiplyAlpha: "none",
        resizeWidth: gmW,
        resizeHeight: gmH,
        resizeQuality: "low",
      }
    : {
        colorSpaceConversion: "none",
        premultiplyAlpha: "none",
      };

  const entry: CachedDecodeEntry = {
    pairKey: pair.pairKey,
    scale,
    generation: gen,
    resolved: null,
    promise: Promise.all([
      createImageBitmap(
        createDecodeBlobWithoutExif(pair.hdr.primaryBytes, pair.hdr.primary),
        baseDecodeOpts,
      ),
      createImageBitmap(
        createDecodeBlobWithoutExif(pair.hdr.gainMapBytes, pair.hdr.gainMap),
        gmDecodeOpts,
      ),
      createImageBitmap(
        createDecodeBlobWithoutExif(pair.sdrBytes, pair.sdrParsed),
        baseDecodeOpts,
      ),
    ]).then(
      ([hdrBaseBmp, hdrGmBmp, sdrBaseBmp]) => {
        const result: DecodedBitmaps = {
          scale,
          gmW,
          gmH,
          hdrBaseBmp,
          hdrGmBmp,
          sdrBaseBmp,
        };
        if (gen !== cacheGeneration || cachedDecode !== entry) {
          closeBitmaps(result);
          throw new Error("Pre-decode cancelled");
        }
        entry.resolved = result;
        return result;
      },
      (err) => {
        if (cachedDecode === entry) {
          cachedDecode = null;
        }
        throw err;
      },
    ),
  };

  cachedDecode = entry;
  return { entry, cacheHit: false };
}

/**
 * Pre-parse and pre-decode an HDR + SDR pair in the background right after file
 * selection, so clicking Bake later runs with ~0 ms decode time.
 */
export async function prepareBakeNative(
  pairKey: string,
  fileA: { name: string; bytes: Uint8Array },
  fileB: { name: string; bytes: Uint8Array },
  scale: number,
): Promise<void> {
  if (
    typeof OffscreenCanvas === "undefined" ||
    typeof createImageBitmap !== "function"
  ) {
    return;
  }
  const normalizedScale = Math.max(1, Math.floor(scale));
  if (!cachedPair || cachedPair.pairKey !== pairKey) {
    dropDecodedCache();
    cachedPair = parseInputPair(pairKey, fileA, fileB);
  }
  const { entry } = getOrStartDecode(cachedPair, normalizedScale);
  await entry.promise;
}

function queryGainUniforms(
  gl: WebGL2RenderingContext,
  prog: WebGLProgram,
): GainUniforms {
  gl.useProgram(prog);
  const u: GainUniforms = {
    hdrBase: gl.getUniformLocation(prog, "uHdrBase"),
    hdrGainMap: gl.getUniformLocation(prog, "uHdrGainMap"),
    sdrBase: gl.getUniformLocation(prog, "uSdrBase"),
    gmSize: gl.getUniformLocation(prog, "uGmSize"),
    tileOrigin: gl.getUniformLocation(prog, "uTileOrigin"),
    gmExact: gl.getUniformLocation(prog, "uGmExact"),
    srcMin: gl.getUniformLocation(prog, "uSrcMin"),
    srcMax: gl.getUniformLocation(prog, "uSrcMax"),
    srcInvGamma: gl.getUniformLocation(prog, "uSrcInvGamma"),
    srcOffsetSdr: gl.getUniformLocation(prog, "uSrcOffsetSdr"),
    srcOffsetHdr: gl.getUniformLocation(prog, "uSrcOffsetHdr"),
    hdrToSdr: gl.getUniformLocation(prog, "uHdrToSdr"),
    lumaWeights: gl.getUniformLocation(prog, "uLumaWeights"),
    multichannel: gl.getUniformLocation(prog, "uMultichannel"),
  };
  gl.uniform1i(u.hdrBase, 0);
  gl.uniform1i(u.hdrGainMap, 1);
  gl.uniform1i(u.sdrBase, 2);
  return u;
}

function getOrCreateGlState(canvasW: number, canvasH: number): CachedGlState {
  if (cachedGl && !cachedGl.gl.isContextLost()) {
    if (
      cachedGl.canvas.width !== canvasW ||
      cachedGl.canvas.height !== canvasH
    ) {
      cachedGl.canvas.width = canvasW;
      cachedGl.canvas.height = canvasH;
      if (cachedCanvasRender?.usesGlCanvas) {
        cachedCanvasRender = null;
      }
    }
    return cachedGl;
  }

  cachedCanvasRender = null;
  const canvas = new OffscreenCanvas(canvasW, canvasH);
  const gl = canvas.getContext("webgl2", {
    alpha: false,
    antialias: false,
    depth: false,
    stencil: false,
    preserveDrawingBuffer: true,
    powerPreference: "high-performance",
  });
  if (!gl) {
    throw new NativeBakeUnsupportedError("WebGL2 context unavailable");
  }

  const hasFloat = Boolean(gl.getExtension("EXT_color_buffer_float"));
  const hasHalfFloat = Boolean(gl.getExtension("EXT_color_buffer_half_float"));
  if (!hasFloat && !hasHalfFloat) {
    throw new NativeBakeUnsupportedError(
      "GPU lacks float render target support (EXT_color_buffer_float)",
    );
  }

  const maxTexSize = gl.getParameter(gl.MAX_TEXTURE_SIZE) as number;
  const vao = gl.createVertexArray();
  const fbo = gl.createFramebuffer();
  if (!vao || !fbo) {
    throw new Error("Failed to initialize WebGL2 VAO/FBO");
  }

  const prog1 = createProgram(gl, FULLSCREEN_VS, PASS1_FS);
  const progFused = createProgram(gl, FULLSCREEN_VS, FUSED_TILE_FS);
  const progReduce = createProgram(gl, FULLSCREEN_VS, REDUCE_FS);
  const prog2 = createProgram(gl, FULLSCREEN_VS, PASS2_FS);

  const u1 = queryGainUniforms(gl, prog1);
  const uFusedBase = queryGainUniforms(gl, progFused);
  const uFused = {
    ...uFusedBase,
    tileHeight: gl.getUniformLocation(progFused, "uTileHeight"),
    minGain: gl.getUniformLocation(progFused, "uMinGain"),
    maxGain: gl.getUniformLocation(progFused, "uMaxGain"),
  };

  gl.useProgram(progReduce);
  const uReduce = {
    minTex: gl.getUniformLocation(progReduce, "uMinTex"),
    maxTex: gl.getUniformLocation(progReduce, "uMaxTex"),
    srcSize: gl.getUniformLocation(progReduce, "uSrcSize"),
  };
  gl.uniform1i(uReduce.minTex, 0);
  gl.uniform1i(uReduce.maxTex, 1);

  gl.useProgram(prog2);
  const u2 = {
    gainTex: gl.getUniformLocation(prog2, "uGainTex"),
    height: gl.getUniformLocation(prog2, "uHeight"),
    minGain: gl.getUniformLocation(prog2, "uMinGain"),
    maxGain: gl.getUniformLocation(prog2, "uMaxGain"),
  };
  gl.uniform1i(u2.gainTex, 0);

  cachedGl = {
    canvas,
    gl,
    maxTexSize,
    hasFloat,
    hasHalfFloat,
    vao,
    fbo,
    prog1,
    progFused,
    progReduce,
    prog2,
    u1,
    uFused,
    uReduce,
    u2,
  };
  return cachedGl;
}

function createFloatTexture(
  gl: WebGL2RenderingContext,
  width: number,
  height: number,
  internalFormat: number,
): WebGLTexture {
  const tex = gl.createTexture();
  if (!tex) throw new Error("Failed to create WebGL2 texture");
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.texStorage2D(gl.TEXTURE_2D, 1, internalFormat, width, height);
  return tex;
}

function uploadBitmapTexture(
  gl: WebGL2RenderingContext,
  bitmap: ImageBitmap,
  linearFilter: boolean,
): WebGLTexture {
  const tex = gl.createTexture();
  if (!tex) throw new Error("Failed to create WebGL2 texture");
  gl.bindTexture(gl.TEXTURE_2D, tex);
  const filter = linearFilter ? gl.LINEAR : gl.NEAREST;
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, 0);
  gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);
  gl.pixelStorei(gl.UNPACK_COLORSPACE_CONVERSION_WEBGL, gl.NONE);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, bitmap);
  return tex;
}

function bindGainUniforms(
  gl: WebGL2RenderingContext,
  u: GainUniforms,
  pair: ParsedPair,
  gmW: number,
  gmH: number,
  tileX: number,
  tileY: number,
  gmExact: boolean,
  multichannel: boolean,
) {
  gl.uniform2i(u.gmSize, gmW, gmH);
  gl.uniform2i(u.tileOrigin, tileX, tileY);
  gl.uniform1i(u.gmExact, gmExact ? 1 : 0);
  gl.uniform3fv(u.srcMin, pair.hdr.metadata.gainMapMin);
  gl.uniform3fv(u.srcMax, pair.hdr.metadata.gainMapMax);
  gl.uniform3fv(u.srcInvGamma, [
    1 / pair.hdr.metadata.gamma[0],
    1 / pair.hdr.metadata.gamma[1],
    1 / pair.hdr.metadata.gamma[2],
  ]);
  gl.uniform3fv(u.srcOffsetSdr, pair.hdr.metadata.offsetSdr);
  gl.uniform3fv(u.srcOffsetHdr, pair.hdr.metadata.offsetHdr);
  gl.uniformMatrix3fv(
    u.hdrToSdr,
    false,
    toColumnMajorMat3(gamutMatrixRowMajor(pair.hdrGamut, pair.sdrGamut)),
  );
  gl.uniform3fv(u.lumaWeights, luminanceWeights(pair.sdrGamut));
  gl.uniform1i(u.multichannel, multichannel ? 1 : 0);
}

/**
 * Run GPU 4x4 parallel min/max reduction pyramid on `gainTex` (size w x h) and read back 32 bytes.
 */
function reduceMinMaxOnGpu(
  state: CachedGlState,
  gainTex: WebGLTexture,
  w: number,
  h: number,
  floatInternalFormat: number,
  multichannel: boolean,
): { minLog2: number; maxLog2: number } {
  const { gl } = state;
  const tempTextures: WebGLTexture[] = [];
  try {
    let curMinTex = gainTex;
    let curMaxTex = gainTex;
    let curW = w;
    let curH = h;

    gl.bindFramebuffer(gl.FRAMEBUFFER, state.fbo);
    gl.useProgram(state.progReduce);
    while (curW > 1 || curH > 1) {
      const nextW = Math.max(1, Math.ceil(curW / 4));
      const nextH = Math.max(1, Math.ceil(curH / 4));
      const nextMinTex = createFloatTexture(
        gl,
        nextW,
        nextH,
        floatInternalFormat,
      );
      const nextMaxTex = createFloatTexture(
        gl,
        nextW,
        nextH,
        floatInternalFormat,
      );
      tempTextures.push(nextMinTex, nextMaxTex);

      gl.framebufferTexture2D(
        gl.FRAMEBUFFER,
        gl.COLOR_ATTACHMENT0,
        gl.TEXTURE_2D,
        nextMinTex,
        0,
      );
      gl.framebufferTexture2D(
        gl.FRAMEBUFFER,
        gl.COLOR_ATTACHMENT1,
        gl.TEXTURE_2D,
        nextMaxTex,
        0,
      );
      gl.drawBuffers([gl.COLOR_ATTACHMENT0, gl.COLOR_ATTACHMENT1]);
      gl.viewport(0, 0, nextW, nextH);

      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, curMinTex);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, curMaxTex);
      gl.uniform2i(state.uReduce.srcSize, curW, curH);
      gl.drawArrays(gl.TRIANGLES, 0, 3);

      curMinTex = nextMinTex;
      curMaxTex = nextMaxTex;
      curW = nextW;
      curH = nextH;
    }

    const minPx = new Float32Array(4);
    const maxPx = new Float32Array(4);
    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT0,
      gl.TEXTURE_2D,
      curMinTex,
      0,
    );
    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT1,
      gl.TEXTURE_2D,
      null,
      0,
    );
    gl.readBuffer(gl.COLOR_ATTACHMENT0);
    gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.FLOAT, minPx);

    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT0,
      gl.TEXTURE_2D,
      curMaxTex,
      0,
    );
    gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.FLOAT, maxPx);

    const minLog2 = multichannel
      ? Math.min(minPx[0], minPx[1], minPx[2])
      : minPx[0];
    const maxLog2 = multichannel
      ? Math.max(maxPx[0], maxPx[1], maxPx[2])
      : maxPx[0];
    return { minLog2, maxLog2 };
  } finally {
    for (const tex of tempTextures) gl.deleteTexture(tex);
  }
}

function finalizeMinMax(rawMin: number, rawMax: number): [number, number] {
  const minLog2 = Math.min(Math.max(rawMin, -14.3), 15.6);
  let maxLog2 = Math.min(Math.max(rawMax, -14.3), 15.6);
  if (Math.abs(maxLog2 - minLog2) < 1e-6) {
    maxLog2 += 0.1;
  }
  return [minLog2, maxLog2];
}

function cleanupFbo(gl: WebGL2RenderingContext, fbo: WebGLFramebuffer) {
  gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
  gl.framebufferTexture2D(
    gl.FRAMEBUFFER,
    gl.COLOR_ATTACHMENT0,
    gl.TEXTURE_2D,
    null,
    0,
  );
  gl.framebufferTexture2D(
    gl.FRAMEBUFFER,
    gl.COLOR_ATTACHMENT1,
    gl.TEXTURE_2D,
    null,
    0,
  );
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);
}

/**
 * Tiled WebGL2 execution for large GainMaps (> 4096px or > MAX_TEXTURE_SIZE).
 * Loop 1 computes global [minLog2, maxLog2] tile-by-tile using a bounded float FBO;
 * Loop 2 renders quantized 8-bit tiles directly and stitches them onto a 2D OffscreenCanvas.
 */
async function renderTiledGainMap(
  state: CachedGlState,
  pair: ParsedPair,
  decoded: DecodedBitmaps,
  multichannel: boolean,
  tileSize: number,
): Promise<{
  outputCanvas: OffscreenCanvas;
  minLog2: number;
  maxLog2: number;
  tileCount: number;
}> {
  const { gl } = state;
  const { gmW, gmH, hdrBaseBmp, hdrGmBmp, sdrBaseBmp } = decoded;

  const outCanvas = new OffscreenCanvas(gmW, gmH);
  const outCtx = outCanvas.getContext("2d", { alpha: false });
  if (!outCtx) {
    throw new NativeBakeUnsupportedError(
      `2D OffscreenCanvas unavailable for ${gmW}x${gmH}`,
    );
  }

  // If the source gainmap already fits in a single GPU texture and isn't 1:1 with gmW x gmH,
  // upload it once and sample via global normalized UV across all tiles (zero seam artifacts).
  const gmExact = hdrGmBmp.width === gmW && hdrGmBmp.height === gmH;
  const sharedSrcGmTex =
    !gmExact &&
    hdrGmBmp.width <= state.maxTexSize &&
    hdrGmBmp.height <= state.maxTexSize
      ? uploadBitmapTexture(gl, hdrGmBmp, true)
      : null;

  const tiles: Array<{ x: number; y: number; w: number; h: number }> = [];
  for (let y = 0; y < gmH; y += tileSize) {
    const h = Math.min(tileSize, gmH - y);
    for (let x = 0; x < gmW; x += tileSize) {
      const w = Math.min(tileSize, gmW - x);
      tiles.push({ x, y, w, h });
    }
  }

  const floatInternalFormat =
    state.hasFloat && tileSize * tileSize <= 8_000_000
      ? gl.RGBA32F
      : gl.RGBA16F;

  let globalMin = 1e9;
  let globalMax = -1e9;

  try {
    gl.bindVertexArray(state.vao);

    // Loop 1: Discover global [minLog2, maxLog2] across all tiles
    for (const tile of tiles) {
      const [hbTile, sbTile, gmTile] = await Promise.all([
        createImageBitmap(hdrBaseBmp, tile.x, tile.y, tile.w, tile.h),
        createImageBitmap(sdrBaseBmp, tile.x, tile.y, tile.w, tile.h),
        gmExact
          ? createImageBitmap(hdrGmBmp, tile.x, tile.y, tile.w, tile.h)
          : Promise.resolve(null),
      ]);

      const tileTextures: WebGLTexture[] = [];
      try {
        const hbTex = uploadBitmapTexture(gl, hbTile, false);
        const sbTex = uploadBitmapTexture(gl, sbTile, false);
        tileTextures.push(hbTex, sbTex);
        hbTile.close();
        sbTile.close();

        let gmTex: WebGLTexture;
        if (gmTile) {
          gmTex = uploadBitmapTexture(gl, gmTile, false);
          tileTextures.push(gmTex);
          gmTile.close();
        } else if (sharedSrcGmTex) {
          gmTex = sharedSrcGmTex;
        } else {
          // Rare case: non-1:1 source GainMap larger than maxTexSize
          const sx = Math.floor((tile.x / gmW) * hdrGmBmp.width);
          const sy = Math.floor((tile.y / gmH) * hdrGmBmp.height);
          const sw = Math.max(
            1,
            Math.min(
              hdrGmBmp.width - sx,
              Math.ceil((tile.w / gmW) * hdrGmBmp.width) + 1,
            ),
          );
          const sh = Math.max(
            1,
            Math.min(
              hdrGmBmp.height - sy,
              Math.ceil((tile.h / gmH) * hdrGmBmp.height) + 1,
            ),
          );
          const subGm = await createImageBitmap(hdrGmBmp, sx, sy, sw, sh, {
            resizeWidth: tile.w,
            resizeHeight: tile.h,
            resizeQuality: "low",
          });
          gmTex = uploadBitmapTexture(gl, subGm, false);
          tileTextures.push(gmTex);
          subGm.close();
        }

        const gainTex = createFloatTexture(
          gl,
          tile.w,
          tile.h,
          floatInternalFormat,
        );
        tileTextures.push(gainTex);

        gl.bindFramebuffer(gl.FRAMEBUFFER, state.fbo);
        gl.framebufferTexture2D(
          gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT0,
          gl.TEXTURE_2D,
          gainTex,
          0,
        );
        gl.framebufferTexture2D(
          gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT1,
          gl.TEXTURE_2D,
          null,
          0,
        );
        gl.drawBuffers([gl.COLOR_ATTACHMENT0]);
        if (
          gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE
        ) {
          throw new NativeBakeUnsupportedError("Float FBO incomplete");
        }

        gl.viewport(0, 0, tile.w, tile.h);
        gl.useProgram(state.prog1);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, hbTex);
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, gmTex);
        gl.activeTexture(gl.TEXTURE2);
        gl.bindTexture(gl.TEXTURE_2D, sbTex);

        bindGainUniforms(
          gl,
          state.u1,
          pair,
          gmW,
          gmH,
          tile.x,
          tile.y,
          gmExact || !sharedSrcGmTex,
          multichannel,
        );
        gl.drawArrays(gl.TRIANGLES, 0, 3);

        const tileMinMax = reduceMinMaxOnGpu(
          state,
          gainTex,
          tile.w,
          tile.h,
          floatInternalFormat,
          multichannel,
        );
        globalMin = Math.min(globalMin, tileMinMax.minLog2);
        globalMax = Math.max(globalMax, tileMinMax.maxLog2);
      } finally {
        hbTile.close();
        sbTile.close();
        gmTile?.close();
        for (const tex of tileTextures) gl.deleteTexture(tex);
        cleanupFbo(gl, state.fbo);
      }
    }

    const [minLog2, maxLog2] = finalizeMinMax(globalMin, globalMax);

    // Loop 2: Fused Pass 1+2 directly into WebGL2 canvas (no float FBO!) -> blit onto 2D output canvas
    for (const tile of tiles) {
      if (state.canvas.width !== tile.w || state.canvas.height !== tile.h) {
        state.canvas.width = tile.w;
        state.canvas.height = tile.h;
      }

      const [hbTile, sbTile, gmTile] = await Promise.all([
        createImageBitmap(hdrBaseBmp, tile.x, tile.y, tile.w, tile.h),
        createImageBitmap(sdrBaseBmp, tile.x, tile.y, tile.w, tile.h),
        gmExact
          ? createImageBitmap(hdrGmBmp, tile.x, tile.y, tile.w, tile.h)
          : Promise.resolve(null),
      ]);

      const tileTextures: WebGLTexture[] = [];
      try {
        const hbTex = uploadBitmapTexture(gl, hbTile, false);
        const sbTex = uploadBitmapTexture(gl, sbTile, false);
        tileTextures.push(hbTex, sbTex);
        hbTile.close();
        sbTile.close();

        let gmTex: WebGLTexture;
        if (gmTile) {
          gmTex = uploadBitmapTexture(gl, gmTile, false);
          tileTextures.push(gmTex);
          gmTile.close();
        } else if (sharedSrcGmTex) {
          gmTex = sharedSrcGmTex;
        } else {
          const sx = Math.floor((tile.x / gmW) * hdrGmBmp.width);
          const sy = Math.floor((tile.y / gmH) * hdrGmBmp.height);
          const sw = Math.max(
            1,
            Math.min(
              hdrGmBmp.width - sx,
              Math.ceil((tile.w / gmW) * hdrGmBmp.width) + 1,
            ),
          );
          const sh = Math.max(
            1,
            Math.min(
              hdrGmBmp.height - sy,
              Math.ceil((tile.h / gmH) * hdrGmBmp.height) + 1,
            ),
          );
          const subGm = await createImageBitmap(hdrGmBmp, sx, sy, sw, sh, {
            resizeWidth: tile.w,
            resizeHeight: tile.h,
            resizeQuality: "low",
          });
          gmTex = uploadBitmapTexture(gl, subGm, false);
          tileTextures.push(gmTex);
          subGm.close();
        }

        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, tile.w, tile.h);
        gl.useProgram(state.progFused);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, hbTex);
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, gmTex);
        gl.activeTexture(gl.TEXTURE2);
        gl.bindTexture(gl.TEXTURE_2D, sbTex);

        bindGainUniforms(
          gl,
          state.uFused,
          pair,
          gmW,
          gmH,
          tile.x,
          tile.y,
          gmExact || !sharedSrcGmTex,
          multichannel,
        );
        gl.uniform1i(state.uFused.tileHeight, tile.h);
        gl.uniform3f(state.uFused.minGain, minLog2, minLog2, minLog2);
        gl.uniform3f(state.uFused.maxGain, maxLog2, maxLog2, maxLog2);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        gl.finish();

        outCtx.drawImage(
          state.canvas,
          0,
          0,
          tile.w,
          tile.h,
          tile.x,
          tile.y,
          tile.w,
          tile.h,
        );
      } finally {
        hbTile.close();
        sbTile.close();
        gmTile?.close();
        for (const tex of tileTextures) gl.deleteTexture(tex);
      }
    }

    return {
      outputCanvas: outCanvas,
      minLog2,
      maxLog2,
      tileCount: tiles.length,
    };
  } finally {
    if (sharedSrcGmTex) gl.deleteTexture(sharedSrcGmTex);
  }
}

function defaultPairKey(
  fileA: { name: string; bytes: Uint8Array },
  fileB: { name: string; bytes: Uint8Array },
): string {
  return `${fileA.name}:${fileA.bytes.byteLength}|${fileB.name}:${fileB.bytes.byteLength}`;
}

export async function bakeUltraHdrNative(
  fileA: { name: string; bytes: Uint8Array } | null,
  fileB: { name: string; bytes: Uint8Array } | null,
  opts: NativeBakeOptions,
  log: (line: string) => void,
): Promise<Uint8Array> {
  if (
    typeof OffscreenCanvas === "undefined" ||
    typeof createImageBitmap !== "function"
  ) {
    throw new NativeBakeUnsupportedError(
      "OffscreenCanvas or createImageBitmap unavailable",
    );
  }

  const t0 = performance.now();

  // 1. Resolve parsed HDR/SDR pair (from cache if pairKey matches)
  const pairKey =
    opts.pairKey ??
    (fileA && fileB ? defaultPairKey(fileA, fileB) : cachedPair?.pairKey);
  if (!pairKey) {
    throw new Error("Missing input JPEG files.");
  }

  let pair: ParsedPair;
  if (cachedPair && cachedPair.pairKey === pairKey) {
    pair = cachedPair;
  } else {
    if (!fileA || !fileB) {
      throw new Error("Cached input pair expired; please re-select files.");
    }
    dropDecodedCache();
    pair = parseInputPair(pairKey, fileA, fileB);
    cachedPair = pair;
  }

  log(`Auto-detected HDR input: ${pair.hdrName} (native GPU pipeline)`);
  log(`HDR ICC gamut: ${gamutLabel(pair.hdrGamut)}`);
  log(`SDR ICC gamut: ${gamutLabel(pair.sdrGamut)}`);

  const scale = Math.max(1, Math.floor(opts.scale));
  const gmW = Math.max(1, Math.floor(pair.fullW / scale));
  const gmH = Math.max(1, Math.floor(pair.fullH / scale));

  // 2. Fast path: if only gainmapQ / targetPeak / outName changed, reuse the already-rendered
  // GainMap canvas directly (works for both single-tile WebGL2 canvas and stitched 2D canvas!).
  const canReuseCanvas =
    cachedCanvasRender !== null &&
    cachedCanvasRender.pairKey === pair.pairKey &&
    cachedCanvasRender.scale === scale &&
    cachedCanvasRender.multichannel === opts.multichannel &&
    cachedCanvasRender.gmW === gmW &&
    cachedCanvasRender.gmH === gmH &&
    (!cachedCanvasRender.usesGlCanvas ||
      (cachedGl !== null && !cachedGl.gl.isContextLost()));

  let minLog2: number;
  let maxLog2: number;
  let outputCanvas: OffscreenCanvas;
  let decodeMs = 0;
  let gpuMs = 0;
  let cacheTag = "";

  if (canReuseCanvas && cachedCanvasRender) {
    minLog2 = cachedCanvasRender.minLog2;
    maxLog2 = cachedCanvasRender.maxLog2;
    outputCanvas = cachedCanvasRender.outputCanvas;
    cacheTag = " [reused GainMap canvas]";
  } else {
    // 3. Get or await pre-decoded ImageBitmaps at target (gmW x gmH)
    const tDec0 = performance.now();
    const { entry, cacheHit } = getOrStartDecode(pair, scale);
    const decoded = await entry.promise;
    const tDec1 = performance.now();
    decodeMs = tDec1 - tDec0;
    if (cacheHit) {
      cacheTag = " [cached decode]";
    }

    // Acquire persistent WebGL2 context (probe small first so we can query MAX_TEXTURE_SIZE safely)
    const probeState = getOrCreateGlState(
      Math.min(gmW, DEFAULT_MAX_TILE_SIZE),
      Math.min(gmH, DEFAULT_MAX_TILE_SIZE),
    );
    const maxTileCap = opts.maxTileSize ?? probeState.maxTexSize;
    const needsTiling =
      gmW > maxTileCap ||
      gmH > maxTileCap ||
      gmW * gmH > AUTO_TILE_PIXEL_THRESHOLD;
    const tileSize = Math.max(
      256,
      Math.min(
        opts.maxTileSize ?? DEFAULT_MAX_TILE_SIZE,
        probeState.maxTexSize,
      ),
    );

    const tGpu0 = performance.now();
    if (needsTiling) {
      const tiled = await renderTiledGainMap(
        probeState,
        pair,
        decoded,
        opts.multichannel,
        tileSize,
      );
      minLog2 = tiled.minLog2;
      maxLog2 = tiled.maxLog2;
      outputCanvas = tiled.outputCanvas;
      gpuMs = performance.now() - tGpu0;
      cacheTag += ` [tiled ${tiled.tileCount}x${tileSize}]`;

      cachedCanvasRender = {
        pairKey: pair.pairKey,
        scale,
        multichannel: opts.multichannel,
        gmW,
        gmH,
        minLog2,
        maxLog2,
        srcTargetPeak:
          Math.pow(2, pair.hdr.metadata.hdrCapacityMax) * SDR_WHITE_NITS,
        outputCanvas,
        usesGlCanvas: false,
      };
    } else {
      // Single-tile fast path (<= 4096x4096 and <= MAX_TEXTURE_SIZE)
      const state = getOrCreateGlState(gmW, gmH);
      const { gl, canvas } = state;

      // Use RGBA16F when GainMap > 8MP (cuts VRAM & bandwidth in half)
      const floatInternalFormat =
        state.hasFloat && gmW * gmH <= 8_000_000 ? gl.RGBA32F : gl.RGBA16F;

      const textures: WebGLTexture[] = [];
      try {
        const gmExact =
          decoded.hdrGmBmp.width === gmW && decoded.hdrGmBmp.height === gmH;
        const hdrBaseTex = uploadBitmapTexture(gl, decoded.hdrBaseBmp, false);
        const hdrGmTex = uploadBitmapTexture(gl, decoded.hdrGmBmp, !gmExact);
        const sdrBaseTex = uploadBitmapTexture(gl, decoded.sdrBaseBmp, false);
        textures.push(hdrBaseTex, hdrGmTex, sdrBaseTex);

        gl.bindVertexArray(state.vao);

        const gainTex = createFloatTexture(gl, gmW, gmH, floatInternalFormat);
        textures.push(gainTex);

        gl.bindFramebuffer(gl.FRAMEBUFFER, state.fbo);
        gl.framebufferTexture2D(
          gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT0,
          gl.TEXTURE_2D,
          gainTex,
          0,
        );
        gl.framebufferTexture2D(
          gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT1,
          gl.TEXTURE_2D,
          null,
          0,
        );
        gl.drawBuffers([gl.COLOR_ATTACHMENT0]);
        if (
          gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE
        ) {
          throw new NativeBakeUnsupportedError("Float FBO incomplete");
        }

        gl.viewport(0, 0, gmW, gmH);
        gl.useProgram(state.prog1);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, hdrBaseTex);
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, hdrGmTex);
        gl.activeTexture(gl.TEXTURE2);
        gl.bindTexture(gl.TEXTURE_2D, sdrBaseTex);

        bindGainUniforms(
          gl,
          state.u1,
          pair,
          gmW,
          gmH,
          0,
          0,
          gmExact,
          opts.multichannel,
        );
        gl.drawArrays(gl.TRIANGLES, 0, 3);

        // Free input textures immediately before reduction
        gl.deleteTexture(hdrBaseTex);
        gl.deleteTexture(hdrGmTex);
        gl.deleteTexture(sdrBaseTex);

        const raw = reduceMinMaxOnGpu(
          state,
          gainTex,
          gmW,
          gmH,
          floatInternalFormat,
          opts.multichannel,
        );
        [minLog2, maxLog2] = finalizeMinMax(raw.minLog2, raw.maxLog2);

        // Pass 2: render quantized 8-bit GainMap to WebGL2 canvas
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, gmW, gmH);
        gl.useProgram(state.prog2);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, gainTex);
        gl.uniform1i(state.u2.height, gmH);
        gl.uniform3f(state.u2.minGain, minLog2, minLog2, minLog2);
        gl.uniform3f(state.u2.maxGain, maxLog2, maxLog2, maxLog2);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        gl.finish();

        gpuMs = performance.now() - tGpu0;
        outputCanvas = canvas;

        cachedCanvasRender = {
          pairKey: pair.pairKey,
          scale,
          multichannel: opts.multichannel,
          gmW,
          gmH,
          minLog2,
          maxLog2,
          srcTargetPeak:
            Math.pow(2, pair.hdr.metadata.hdrCapacityMax) * SDR_WHITE_NITS,
          outputCanvas,
          usesGlCanvas: true,
        };
      } finally {
        for (const tex of textures) gl.deleteTexture(tex);
        cleanupFbo(gl, state.fbo);
      }
    }
  }

  // 8. Encode GainMap with browser's native SIMD JPEG encoder
  const tEnc0 = performance.now();
  const quality = Math.min(1, Math.max(0.01, opts.gainmapQ / 100));
  const gmBlob = await outputCanvas.convertToBlob({
    type: "image/jpeg",
    quality,
  });
  const gmBytes = new Uint8Array(await gmBlob.arrayBuffer());
  const tEnc1 = performance.now();

  // 9. Losslessly mux original SDR JPEG + GainMap JPEG + ISO 21496-1 + XMP + MPF
  const srcTargetPeak =
    Math.pow(2, pair.hdr.metadata.hdrCapacityMax) * SDR_WHITE_NITS;
  const targetPeak =
    opts.targetPeak && opts.targetPeak > 0
      ? opts.targetPeak
      : srcTargetPeak > 0
        ? srcTargetPeak
        : 1600.0;
  const hdrCapacityMax = Math.max(0, Math.log2(targetPeak / SDR_WHITE_NITS));

  log(
    `Source gain map target peak: ${srcTargetPeak.toFixed(1)} nits (hdr_capacity_max=${Math.pow(2, pair.hdr.metadata.hdrCapacityMax).toFixed(3)})`,
  );
  log(`Using target peak brightness: ${targetPeak.toFixed(1)} nits`);

  const outMeta: GainMapMetadata = {
    gainMapMin: [minLog2, minLog2, minLog2],
    gainMapMax: [maxLog2, maxLog2, maxLog2],
    gamma: [1, 1, 1],
    offsetSdr: [GAIN_OFFSET, GAIN_OFFSET, GAIN_OFFSET],
    offsetHdr: [GAIN_OFFSET, GAIN_OFFSET, GAIN_OFFSET],
    hdrCapacityMin: 0,
    hdrCapacityMax,
    useBaseColorSpace: true,
    backwardDirection: false,
  };

  const output = muxUltraHdrJpeg(
    pair.sdrBytes,
    pair.sdrParsed,
    gmBytes,
    outMeta,
  );
  const tEnd = performance.now();
  log(
    `Native GPU bake complete in ${(tEnd - t0).toFixed(0)} ms${cacheTag} (decode ${decodeMs.toFixed(0)} ms, GPU ${gpuMs.toFixed(0)} ms, encode ${(tEnc1 - tEnc0).toFixed(0)} ms, mux ${(tEnd - tEnc1).toFixed(0)} ms)`,
  );

  return output;
}
