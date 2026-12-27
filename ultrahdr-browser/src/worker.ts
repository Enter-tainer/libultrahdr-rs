import {
  WASI,
  File,
  Directory,
  OpenFile,
  PreopenDirectory,
  ConsoleStdout,
} from "@bjorn3/browser_wasi_shim";
import {
  bakeUltraHdrNative,
  buildMotionPhotoNative,
  clearBakeCacheNative,
  detectExternalHdrContainer,
  NativeBakeUnsupportedError,
  prepareBakeNative,
} from "./native";
import type { WorkerRequest, WorkerStatus } from "./types/worker";

const rootDir = new Directory(new Map());
let wasmModulePromise: Promise<WebAssembly.Module> | null = null;
let cachedRawPair: {
  pairKey: string;
  files: Array<{ name: string; bytes: Uint8Array }>;
} | null = null;

function resetFs() {
  rootDir.contents = new Map();
}

function writeFile(path: string, data: Uint8Array) {
  rootDir.contents.set(path, new File(data, { readonly: false }));
}

function readFile(path: string): Uint8Array | null {
  const entry = rootDir.contents.get(path);
  if (!entry || !(entry instanceof File)) return null;
  return entry.data as Uint8Array;
}

const workerSelf = self as unknown as {
  location?: Location;
  postMessage: (message: WorkerStatus, transfer?: Transferable[]) => void;
};

function emit(msg: WorkerStatus, transfer?: Transferable[]) {
  if (transfer && transfer.length > 0) {
    workerSelf.postMessage(msg, transfer);
  } else {
    workerSelf.postMessage(msg);
  }
}

function emitOutputBytes(outName: string, outBytes: Uint8Array) {
  const outBuffer =
    outBytes.byteOffset === 0 &&
    outBytes.byteLength === outBytes.buffer.byteLength
      ? (outBytes.buffer as ArrayBuffer)
      : outBytes.slice().buffer;
  emit(
    {
      type: "done",
      payload: {
        fileName: outName,
        buffer: outBuffer,
      },
    },
    [outBuffer],
  );
}

function loadWasmModule(): Promise<WebAssembly.Module> {
  if (!wasmModulePromise) {
    emit({ type: "status", payload: "Fetching wasm…" });
    const baseOrigin = workerSelf.location?.origin || "http://localhost";
    const wasmUrl = new URL(
      `${import.meta.env.BASE_URL || "/"}ultrahdr-bake.wasm`,
      baseOrigin,
    ).toString();
    wasmModulePromise = (async () => {
      const response = await fetch(wasmUrl);
      if (!response.ok) {
        throw new Error(`Failed to fetch wasm: HTTP ${response.status}`);
      }
      if (typeof WebAssembly.compileStreaming === "function") {
        try {
          return await WebAssembly.compileStreaming(response.clone());
        } catch {
          // Fall back when the server does not serve application/wasm MIME type.
        }
      }
      const bytes = await response.arrayBuffer();
      return WebAssembly.compile(bytes);
    })().catch((err) => {
      wasmModulePromise = null;
      throw err;
    });
  }
  return wasmModulePromise;
}

const SAFE_MOTION_NAMES = ["motion1.bin", "motion2.bin"];

function resolveBakeFiles(
  req: Extract<WorkerRequest, { type: "bake" }>,
): Array<{ name: string; bytes: Uint8Array }> {
  if (req.files && req.files.length === 2) {
    const resolved = req.files.slice(0, 2).map((f) => ({
      name: f.name,
      bytes: new Uint8Array(f.buffer),
    }));
    if (req.pairKey) {
      cachedRawPair = { pairKey: req.pairKey, files: resolved };
    }
    return resolved;
  }
  if (req.pairKey && cachedRawPair && cachedRawPair.pairKey === req.pairKey) {
    return cachedRawPair.files;
  }
  throw new Error("Need exactly two JPEG inputs");
}

function safeBakeFileName(idx: number, bytes: Uint8Array): string {
  const ext = detectExternalHdrContainer(bytes) ?? "jpg";
  return `input${idx + 1}.${ext}`;
}

async function runBakeWasi(
  files: Array<{ name: string; bytes: Uint8Array }>,
  opts: Extract<WorkerRequest, { type: "bake" }>["opts"],
) {
  emit({ type: "status", payload: "Preparing WASI FS…" });
  resetFs();
  const safeNames = [
    safeBakeFileName(0, files[0].bytes),
    safeBakeFileName(1, files[1].bytes),
  ];
  for (let i = 0; i < 2; i++) {
    writeFile(safeNames[i], files[i].bytes);
  }

  const args = [
    "ultrahdr-bake.wasm",
    "--out",
    opts.outName,
    "--gm-q",
    opts.gainmapQ.toString(),
    "--scale",
    opts.scale.toString(),
  ];
  args.push(`--multichannel=${opts.multichannel}`);
  if (opts.targetPeak !== undefined) {
    args.push("--target-peak", opts.targetPeak.toString());
  }
  // Always rely on CLI auto-detection: provide two positional inputs.
  args.push(safeNames[0], safeNames[1]);

  await runCli(args, opts.outName);
}

async function runPrepareBake(
  req: Extract<WorkerRequest, { type: "prepare-bake" }>,
) {
  if (req.files.length !== 2) return;
  const files = req.files.slice(0, 2).map((f) => ({
    name: f.name,
    bytes: new Uint8Array(f.buffer),
  }));
  cachedRawPair = { pairKey: req.pairKey, files };
  try {
    await prepareBakeNative(req.pairKey, files[0], files[1], req.scale);
  } catch {
    // Silent best-effort background pre-decode; errors will surface on actual bake if any.
  }
}

async function runBake(req: Extract<WorkerRequest, { type: "bake" }>) {
  const files = resolveBakeFiles(req);
  const engine = req.opts.engine ?? "native";
  if (engine === "native") {
    emit({ type: "status", payload: "Running native GPU pipeline…" });
    try {
      const outBytes = await bakeUltraHdrNative(
        files[0],
        files[1],
        {
          gainmapQ: req.opts.gainmapQ,
          scale: req.opts.scale,
          multichannel: req.opts.multichannel,
          targetPeak: req.opts.targetPeak,
          pairKey: req.pairKey,
        },
        (line) => emit({ type: "stdout", payload: line }),
      );
      emitOutputBytes(req.opts.outName, outBytes);
      return;
    } catch (err) {
      if (err instanceof NativeBakeUnsupportedError) {
        emit({
          type: "stdout",
          payload: `Native GPU pipeline unavailable (${err.message}); falling back to WASI…`,
        });
      } else {
        throw err;
      }
    }
  }
  await runBakeWasi(files, req.opts);
}

async function runMotion(req: Extract<WorkerRequest, { type: "motion" }>) {
  if (req.files.length !== 2) {
    throw new Error("Need exactly two inputs (photo + video)");
  }
  const engine = req.opts.engine ?? "native";
  if (engine === "native") {
    emit({ type: "status", payload: "Running native GPU pipeline…" });
    const outBytes = buildMotionPhotoNative(
      {
        name: req.files[0].name,
        bytes: new Uint8Array(req.files[0].buffer),
      },
      {
        name: req.files[1].name,
        bytes: new Uint8Array(req.files[1].buffer),
      },
      req.opts.timestampUs ?? 0,
      (line) => emit({ type: "stdout", payload: line }),
    );
    emitOutputBytes(req.opts.outName, outBytes);
    return;
  }

  emit({ type: "status", payload: "Preparing WASI FS…" });
  resetFs();
  const files = req.files.slice(0, 2);
  for (let i = 0; i < files.length; i++) {
    writeFile(SAFE_MOTION_NAMES[i], new Uint8Array(files[i].buffer));
  }

  const args = ["ultrahdr-bake.wasm", "motion", "--out", req.opts.outName];
  if (req.opts.timestampUs !== undefined) {
    args.push("--timestamp-us", req.opts.timestampUs.toString());
  }
  args.push(SAFE_MOTION_NAMES[0], SAFE_MOTION_NAMES[1]);

  await runCli(args, req.opts.outName);
}

async function runCli(args: string[], outName: string) {
  try {
    const fds = [
      new OpenFile(new File(new Uint8Array())),
      ConsoleStdout.lineBuffered((line) =>
        emit({ type: "stdout", payload: line }),
      ),
      ConsoleStdout.lineBuffered((line) =>
        emit({ type: "stderr", payload: line }),
      ),
      new PreopenDirectory("", rootDir.contents),
    ];
    const wasi = new WASI(args, [], fds, {});

    const wasmModule = await loadWasmModule();

    emit({ type: "status", payload: "Running ultrahdr-bake…" });
    const instance = await WebAssembly.instantiate(wasmModule, {
      wasi_snapshot_preview1: wasi.wasiImport,
      env: {
        setjmp: () => 0,
        longjmp: () => {
          throw new Error("longjmp called");
        },
        // Kept as harmless no-ops: libheif's plugin registry used to import them, and a
        // "nothing loaded" answer is the safe reply for any future dynamic loader.
        dlopen: () => 0,
        dlsym: () => 0,
        dlclose: () => 0,
        dlerror: () => 0,
      },
    });
    const exitCode = wasi.start(
      instance as unknown as {
        exports: { memory: WebAssembly.Memory; _start: () => unknown };
      },
    );
    if (exitCode !== 0) {
      throw new Error(`ultrahdr-bake exited with code ${exitCode}`);
    }

    const outBytes = readFile(outName);
    if (!outBytes) {
      throw new Error("Output file missing");
    }
    emitOutputBytes(outName, outBytes);
  } finally {
    resetFs();
  }
}

self.onmessage = (event: MessageEvent<WorkerRequest>) => {
  const req = event.data;
  if (req.type === "prepare-bake") {
    void runPrepareBake(req);
  } else if (req.type === "clear-bake-cache") {
    cachedRawPair = null;
    clearBakeCacheNative();
  } else if (req.type === "bake") {
    runBake(req).catch((err) =>
      emit({ type: "error", payload: err.message || String(err) }),
    );
  } else if (req.type === "motion") {
    runMotion(req).catch((err) =>
      emit({ type: "error", payload: err.message || String(err) }),
    );
  }
};
