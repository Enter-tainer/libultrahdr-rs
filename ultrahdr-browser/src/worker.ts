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
  NativeBakeUnsupportedError,
} from "./native";
import type { WorkerRequest, WorkerStatus } from "./types/worker";

const rootDir = new Directory(new Map());
let wasmModulePromise: Promise<WebAssembly.Module> | null = null;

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

const SAFE_BAKE_NAMES = ["input1.jpg", "input2.jpg"];
const SAFE_MOTION_NAMES = ["motion1.bin", "motion2.bin"];

async function runBakeWasi(req: Extract<WorkerRequest, { type: "bake" }>) {
  emit({ type: "status", payload: "Preparing WASI FS…" });
  resetFs();
  const files = req.files.slice(0, 2);
  for (let i = 0; i < files.length; i++) {
    writeFile(SAFE_BAKE_NAMES[i], new Uint8Array(files[i].buffer));
  }

  const args = [
    "ultrahdr-bake.wasm",
    "--out",
    req.opts.outName,
    "--gm-q",
    req.opts.gainmapQ.toString(),
    "--scale",
    req.opts.scale.toString(),
  ];
  args.push(`--multichannel=${req.opts.multichannel}`);
  if (req.opts.targetPeak !== undefined) {
    args.push("--target-peak", req.opts.targetPeak.toString());
  }
  // Always rely on CLI auto-detection: provide two positional inputs.
  args.push(SAFE_BAKE_NAMES[0], SAFE_BAKE_NAMES[1]);

  await runCli(args, req.opts.outName);
}

async function runBake(req: Extract<WorkerRequest, { type: "bake" }>) {
  if (req.files.length !== 2) {
    throw new Error("Need exactly two JPEG inputs");
  }
  const engine = req.opts.engine ?? "native";
  if (engine === "native") {
    emit({ type: "status", payload: "Running native GPU pipeline…" });
    try {
      const outBytes = await bakeUltraHdrNative(
        {
          name: req.files[0].name,
          bytes: new Uint8Array(req.files[0].buffer),
        },
        {
          name: req.files[1].name,
          bytes: new Uint8Array(req.files[1].buffer),
        },
        {
          gainmapQ: req.opts.gainmapQ,
          scale: req.opts.scale,
          multichannel: req.opts.multichannel,
          targetPeak: req.opts.targetPeak,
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
  await runBakeWasi(req);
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
  if (req.type === "bake") {
    runBake(req).catch((err) =>
      emit({ type: "error", payload: err.message || String(err) }),
    );
  } else if (req.type === "motion") {
    runMotion(req).catch((err) =>
      emit({ type: "error", payload: err.message || String(err) }),
    );
  }
};
