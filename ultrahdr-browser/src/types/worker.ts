export type EngineKind = "native" | "wasi";

export type WorkerStatus =
  | { type: "status"; payload: string }
  | { type: "stdout"; payload: string }
  | { type: "stderr"; payload: string }
  | { type: "done"; payload: { fileName: string; buffer: ArrayBuffer } }
  | { type: "error"; payload: string };

export type InFile = {
  name: string;
  buffer: ArrayBuffer;
};

export type PrepareBakeRequest = {
  type: "prepare-bake";
  pairKey: string;
  files: InFile[];
  scale: number;
};

export type ClearBakeCacheRequest = {
  type: "clear-bake-cache";
};

export type BakeRequest = {
  type: "bake";
  pairKey?: string;
  files?: InFile[];
  opts: {
    outName: string;
    gainmapQ: number;
    scale: number;
    multichannel: boolean;
    targetPeak?: number;
    engine?: EngineKind;
  };
};

export type MotionRequest = {
  type: "motion";
  files: InFile[];
  opts: {
    outName: string;
    timestampUs?: number;
    engine?: EngineKind;
  };
};

export type WorkerRequest =
  | PrepareBakeRequest
  | ClearBakeCacheRequest
  | BakeRequest
  | MotionRequest;
