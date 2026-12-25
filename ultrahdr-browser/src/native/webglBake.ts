// Browser-native WebGL2 + createImageBitmap UltraHDR GainMap baker.
// Uses the browser's native multi-threaded SIMD JPEG decoder (createImageBitmap)
// and a persistent WebGL2 context to compute the GainMap in tens of milliseconds
// even for 30-60MP camera photos.

import {
  type ColorGamut,
  type GainMapMetadata,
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
}

const SDR_WHITE_NITS = 203.0;
const GAIN_OFFSET = 1e-7;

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

// Pass 1: Reconstruct linear HDR from (hdrBase + hdrGainMap), compare against sdrBase,
// and emit log2 gain per pixel at target gainmap resolution (gmW x gmH).
const PASS1_FS = `#version 300 es
precision highp float;

uniform sampler2D uHdrBase;
uniform sampler2D uHdrGainMap;
uniform sampler2D uSdrBase;
uniform ivec2 uGmSize;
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

void main() {
  ivec2 gmCoord = ivec2(gl_FragCoord.xy);
  vec3 hdrBaseGamma = texelFetch(uHdrBase, gmCoord, 0).rgb;
  vec3 sdrBaseGamma = texelFetch(uSdrBase, gmCoord, 0).rgb;

  vec3 gmEncoded;
  if (uGmExact != 0) {
    gmEncoded = texelFetch(uHdrGainMap, gmCoord, 0).rgb;
  } else {
    vec2 uv = (vec2(gmCoord) + 0.5) / vec2(uGmSize);
    gmEncoded = texture(uHdrGainMap, uv).rgb;
  }

  // Apply ISO 21496-1 inverse gain map to reconstruct full linear HDR (weight = 1.0)
  vec3 gmLin = pow(clamp(gmEncoded, vec3(0.0), vec3(1.0)), uSrcInvGamma);
  vec3 logBoost = mix(uSrcMin, uSrcMax, gmLin);
  vec3 hdrBaseLin = max(srgbToLinear(hdrBaseGamma), vec3(0.0));
  vec3 hdrLin = max((hdrBaseLin + uSrcOffsetSdr) * exp2(logBoost) - uSrcOffsetHdr, vec3(0.0));

  // Convert HDR into SDR gamut
  hdrLin = max(uHdrToSdr * hdrLin, vec3(0.0));
  vec3 sdrLin = max(srgbToLinear(sdrBaseGamma), vec3(0.0));

  vec3 hdrNits = hdrLin * 203.0;
  vec3 sdrNits = sdrLin * 203.0;

  if (uMultichannel != 0) {
    vec3 g = vec3(
      computeGainScalar(sdrNits.r, hdrNits.r),
      computeGainScalar(sdrNits.g, hdrNits.g),
      computeGainScalar(sdrNits.b, hdrNits.b)
    );
    outGain = vec4(g, 1.0);
  } else {
    float sdrY = dot(sdrNits, uLumaWeights);
    float hdrY = dot(hdrNits, uLumaWeights);
    float g = computeGainScalar(sdrY, hdrY);
    outGain = vec4(g, g, g, 1.0);
  }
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

// Pass 2: Affine-map log2 gain into [0, 1] 8-bit GainMap and flip Y so row 0 is at canvas top.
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

interface CachedGlState {
  canvas: OffscreenCanvas;
  gl: WebGL2RenderingContext;
  maxTexSize: number;
  hasFloat: boolean;
  hasHalfFloat: boolean;
  vao: WebGLVertexArrayObject;
  fbo: WebGLFramebuffer;
  prog1: WebGLProgram;
  progReduce: WebGLProgram;
  prog2: WebGLProgram;
  u1: {
    hdrBase: WebGLUniformLocation | null;
    hdrGainMap: WebGLUniformLocation | null;
    sdrBase: WebGLUniformLocation | null;
    gmSize: WebGLUniformLocation | null;
    gmExact: WebGLUniformLocation | null;
    srcMin: WebGLUniformLocation | null;
    srcMax: WebGLUniformLocation | null;
    srcInvGamma: WebGLUniformLocation | null;
    srcOffsetSdr: WebGLUniformLocation | null;
    srcOffsetHdr: WebGLUniformLocation | null;
    hdrToSdr: WebGLUniformLocation | null;
    lumaWeights: WebGLUniformLocation | null;
    multichannel: WebGLUniformLocation | null;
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

let cachedGl: CachedGlState | null = null;

function getOrCreateGlState(gmW: number, gmH: number): CachedGlState {
  if (cachedGl && !cachedGl.gl.isContextLost()) {
    if (cachedGl.canvas.width !== gmW || cachedGl.canvas.height !== gmH) {
      cachedGl.canvas.width = gmW;
      cachedGl.canvas.height = gmH;
    }
    return cachedGl;
  }

  const canvas = new OffscreenCanvas(gmW, gmH);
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
  const progReduce = createProgram(gl, FULLSCREEN_VS, REDUCE_FS);
  const prog2 = createProgram(gl, FULLSCREEN_VS, PASS2_FS);

  // Set constant texture unit uniforms once
  gl.useProgram(prog1);
  const u1 = {
    hdrBase: gl.getUniformLocation(prog1, "uHdrBase"),
    hdrGainMap: gl.getUniformLocation(prog1, "uHdrGainMap"),
    sdrBase: gl.getUniformLocation(prog1, "uSdrBase"),
    gmSize: gl.getUniformLocation(prog1, "uGmSize"),
    gmExact: gl.getUniformLocation(prog1, "uGmExact"),
    srcMin: gl.getUniformLocation(prog1, "uSrcMin"),
    srcMax: gl.getUniformLocation(prog1, "uSrcMax"),
    srcInvGamma: gl.getUniformLocation(prog1, "uSrcInvGamma"),
    srcOffsetSdr: gl.getUniformLocation(prog1, "uSrcOffsetSdr"),
    srcOffsetHdr: gl.getUniformLocation(prog1, "uSrcOffsetHdr"),
    hdrToSdr: gl.getUniformLocation(prog1, "uHdrToSdr"),
    lumaWeights: gl.getUniformLocation(prog1, "uLumaWeights"),
    multichannel: gl.getUniformLocation(prog1, "uMultichannel"),
  };
  gl.uniform1i(u1.hdrBase, 0);
  gl.uniform1i(u1.hdrGainMap, 1);
  gl.uniform1i(u1.sdrBase, 2);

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
    progReduce,
    prog2,
    u1,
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

export async function bakeUltraHdrNative(
  fileA: { name: string; bytes: Uint8Array },
  fileB: { name: string; bytes: Uint8Array },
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

  // 1. Auto-detect which input is HDR (UltraHDR with GainMap) vs SDR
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

  log(`Auto-detected HDR input: ${hdrName} (native GPU pipeline)`);
  log(`HDR ICC gamut: ${gamutLabel(hdrGamut)}`);
  log(`SDR ICC gamut: ${gamutLabel(sdrGamut)}`);

  const scale = Math.max(1, Math.floor(opts.scale));
  const gmW = Math.max(1, Math.floor(fullW / scale));
  const gmH = Math.max(1, Math.floor(fullH / scale));

  // 2. Acquire or reuse persistent WebGL2 context & compiled programs
  const state = getOrCreateGlState(gmW, gmH);
  const { gl, canvas } = state;

  if (gmW > state.maxTexSize || gmH > state.maxTexSize) {
    throw new NativeBakeUnsupportedError(
      `GainMap ${gmW}x${gmH} exceeds GPU MAX_TEXTURE_SIZE (${state.maxTexSize})`,
    );
  }

  // Use RGBA16F when GainMap > 8MP (cuts VRAM & bandwidth in half; ~0.008 stop precision << 8-bit step)
  const floatInternalFormat =
    state.hasFloat && gmW * gmH <= 8_000_000 ? gl.RGBA32F : gl.RGBA16F;

  // 3. Parallel native JPEG decoding.
  // When scale > 1, decode directly to target GainMap size (gmW x gmH) via createImageBitmap
  // so GPU texture upload drops 4x (360 MB -> 90 MB on 30MP) and 60MP photos fit inside 8192 textures.
  const tDec0 = performance.now();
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

  const shouldResizeSrcGm = hdr.gainMap.width > gmW || hdr.gainMap.height > gmH;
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

  const [hdrBaseBmp, hdrGmBmp, sdrBaseBmp] = await Promise.all([
    createImageBitmap(
      createDecodeBlobWithoutExif(hdr.primaryBytes, hdr.primary),
      baseDecodeOpts,
    ),
    createImageBitmap(
      createDecodeBlobWithoutExif(hdr.gainMapBytes, hdr.gainMap),
      gmDecodeOpts,
    ),
    createImageBitmap(
      createDecodeBlobWithoutExif(sdrBytes, sdrParsed),
      baseDecodeOpts,
    ),
  ]);
  const tDec1 = performance.now();

  const textures: WebGLTexture[] = [];

  try {
    // 4. Upload decoded images to GPU textures
    const gmExact = hdrGmBmp.width === gmW && hdrGmBmp.height === gmH;
    const hdrBaseTex = uploadBitmapTexture(gl, hdrBaseBmp, false);
    const hdrGmTex = uploadBitmapTexture(gl, hdrGmBmp, !gmExact);
    const sdrBaseTex = uploadBitmapTexture(gl, sdrBaseBmp, false);
    textures.push(hdrBaseTex, hdrGmTex, sdrBaseTex);

    hdrBaseBmp.close();
    hdrGmBmp.close();
    sdrBaseBmp.close();

    gl.bindVertexArray(state.vao);

    // 5. Pass 1: compute per-pixel log2 gain into gainTex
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
    if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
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

    gl.uniform2i(state.u1.gmSize, gmW, gmH);
    gl.uniform1i(state.u1.gmExact, gmExact ? 1 : 0);
    gl.uniform3fv(state.u1.srcMin, hdr.metadata.gainMapMin);
    gl.uniform3fv(state.u1.srcMax, hdr.metadata.gainMapMax);
    gl.uniform3fv(state.u1.srcInvGamma, [
      1 / hdr.metadata.gamma[0],
      1 / hdr.metadata.gamma[1],
      1 / hdr.metadata.gamma[2],
    ]);
    gl.uniform3fv(state.u1.srcOffsetSdr, hdr.metadata.offsetSdr);
    gl.uniform3fv(state.u1.srcOffsetHdr, hdr.metadata.offsetHdr);
    gl.uniformMatrix3fv(
      state.u1.hdrToSdr,
      false,
      toColumnMajorMat3(gamutMatrixRowMajor(hdrGamut, sdrGamut)),
    );
    gl.uniform3fv(state.u1.lumaWeights, luminanceWeights(sdrGamut));
    gl.uniform1i(state.u1.multichannel, opts.multichannel ? 1 : 0);

    gl.drawArrays(gl.TRIANGLES, 0, 3);

    // Free input textures immediately before reduction
    gl.deleteTexture(hdrBaseTex);
    gl.deleteTexture(hdrGmTex);
    gl.deleteTexture(sdrBaseTex);

    // 6. GPU parallel min/max reduction pyramid down to 1x1
    let curMinTex = gainTex;
    let curMaxTex = gainTex;
    let curW = gmW;
    let curH = gmH;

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
      textures.push(nextMinTex, nextMaxTex);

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

    // Read back 1x1 min and 1x1 max (32 bytes total)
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

    // Merge channel min/max to keep XMP and ISO 21496-1 consistent (matching libultrahdr)
    let minLog2 = opts.multichannel
      ? Math.min(minPx[0], minPx[1], minPx[2])
      : minPx[0];
    let maxLog2 = opts.multichannel
      ? Math.max(maxPx[0], maxPx[1], maxPx[2])
      : maxPx[0];

    minLog2 = Math.min(Math.max(minLog2, -14.3), 15.6);
    maxLog2 = Math.min(Math.max(maxLog2, -14.3), 15.6);
    if (Math.abs(maxLog2 - minLog2) < 1e-6) {
      maxLog2 += 0.1;
    }

    // 7. Pass 2: render quantized 8-bit GainMap to the OffscreenCanvas default framebuffer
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

    const tGpu1 = performance.now();

    // 8. Encode GainMap with browser's native SIMD JPEG encoder
    const quality = Math.min(1, Math.max(0.01, opts.gainmapQ / 100));
    const gmBlob = await canvas.convertToBlob({
      type: "image/jpeg",
      quality,
    });
    const gmBytes = new Uint8Array(await gmBlob.arrayBuffer());
    const tEnc1 = performance.now();

    // 9. Losslessly mux original SDR JPEG + GainMap JPEG + ISO 21496-1 + XMP + MPF
    const srcTargetPeak =
      Math.pow(2, hdr.metadata.hdrCapacityMax) * SDR_WHITE_NITS;
    const targetPeak =
      opts.targetPeak && opts.targetPeak > 0
        ? opts.targetPeak
        : srcTargetPeak > 0
          ? srcTargetPeak
          : 1600.0;
    const hdrCapacityMax = Math.max(0, Math.log2(targetPeak / SDR_WHITE_NITS));

    log(
      `Source gain map target peak: ${srcTargetPeak.toFixed(1)} nits (hdr_capacity_max=${Math.pow(2, hdr.metadata.hdrCapacityMax).toFixed(3)})`,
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

    const output = muxUltraHdrJpeg(sdrBytes, sdrParsed, gmBytes, outMeta);
    const tEnd = performance.now();
    log(
      `Native GPU bake complete in ${(tEnd - t0).toFixed(0)} ms (decode ${(tDec1 - tDec0).toFixed(0)} ms, GPU ${(tGpu1 - tDec1).toFixed(0)} ms, encode ${(tEnc1 - tGpu1).toFixed(0)} ms, mux ${(tEnd - tEnc1).toFixed(0)} ms)`,
    );

    return output;
  } finally {
    hdrBaseBmp.close();
    hdrGmBmp.close();
    sdrBaseBmp.close();
    for (const tex of textures) gl.deleteTexture(tex);
    // Detach FBO attachments so freed textures are released immediately
    gl.bindFramebuffer(gl.FRAMEBUFFER, state.fbo);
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
}
