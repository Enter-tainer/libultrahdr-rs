import React from "react";
import {
  AlertTriangle,
  ArrowRight,
  ChevronDown,
  ChevronUp,
  Download,
  Film,
  FolderOpen,
  Image as ImageIcon,
  Loader2,
  Sparkles,
  Upload,
  Wand2,
  X,
} from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "./components/ui/tabs";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "./components/ui/card";
import { Label } from "./components/ui/label";
import { Input } from "./components/ui/input";
import { Button } from "./components/ui/button";
import { Select } from "./components/ui/select";
import { BatchFolderTab } from "./components/BatchFolderTab";
import {
  useI18n,
  supportedLanguages,
  statusKeyFromMessage,
  type Lang,
  type TranslationKey,
} from "./lib/i18n";
import {
  detectExternalHdrContainer,
  externalHdrBadge,
  gamutLabel,
  inspectJpegSummary,
  probeExternalHdr,
  type JpegSummary,
  type ProbedExternalHdr,
} from "./native";
import type { EngineKind, WorkerStatus } from "./types/worker";

type Mode = "bake" | "batch" | "motion";
type MediaKind = "jpeg" | "png" | "jxl" | "video" | "unknown";

type StatusEntry = {
  key?: TranslationKey;
  text?: string;
  params?: Record<string, string | number>;
};

type InspectedFile = {
  id: string;
  file: File;
  kind: MediaKind;
  previewUrl: string;
  summary: JpegSummary | null;
  externalHdr: ProbedExternalHdr | null;
};

type OutputResult = {
  url: string;
  gainMapUrl: string | null;
  fileName: string;
  bytes: Uint8Array;
  size: number;
  elapsedMs: number;
  engine: EngineKind;
  summary: JpegSummary | null;
  sdrBaselineSize: number | null;
};

const worker = new Worker(new URL("./worker.ts", import.meta.url), {
  type: "module",
});

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(kb < 100 ? 1 : 0)} KB`;
  const mb = kb / 1024;
  return `${mb.toFixed(mb < 10 ? 2 : 1)} MB`;
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

function formatDelta(deltaBytes: number, baseBytes: number): string {
  const sign = deltaBytes >= 0 ? "+" : "-";
  const pct =
    baseBytes > 0 ? ((Math.abs(deltaBytes) / baseBytes) * 100).toFixed(1) : "0";
  return `${sign}${formatBytes(Math.abs(deltaBytes))} (${sign}${pct}%)`;
}

function formatMegapixels(w: number, h: number): string {
  const mp = (w * h) / 1_000_000;
  return `${mp.toFixed(mp >= 10 ? 1 : 2)} MP`;
}

function appendSuffix(filename: string, suffix: string, fallbackExt: string) {
  const lastDot = filename.lastIndexOf(".");
  if (lastDot > 0 && lastDot < filename.length - 1) {
    const base = filename.slice(0, lastDot);
    const ext = filename.slice(lastDot);
    return `${base}${suffix}${ext}`;
  }
  return `${filename}${suffix}.${fallbackExt}`;
}

function detectMediaKind(file: File): MediaKind {
  const ext = file.name.split(".").pop()?.toLowerCase();
  if (file.type === "image/jpeg" || ext === "jpg" || ext === "jpeg") {
    return "jpeg";
  }
  if (file.type === "image/png" || ext === "png") {
    return "png";
  }
  if (file.type === "image/jxl" || ext === "jxl") {
    return "jxl";
  }
  if (
    file.type.startsWith("video/") ||
    ext === "mp4" ||
    ext === "m4v" ||
    ext === "mov" ||
    ext === "qt"
  ) {
    return "video";
  }
  return "unknown";
}

function isInspectedHdr(item: InspectedFile): boolean {
  return Boolean(item.summary?.hasGainMap || item.externalHdr?.isHdr);
}

function isInspectedSdrJpeg(item: InspectedFile): boolean {
  return Boolean(item.summary && !item.summary.hasGainMap);
}

function inspectedDimensions(
  item: InspectedFile,
): { width: number; height: number } | null {
  if (item.summary) {
    return { width: item.summary.width, height: item.summary.height };
  }
  if (item.externalHdr) {
    return { width: item.externalHdr.width, height: item.externalHdr.height };
  }
  return null;
}

function defaultBakeOutName(items: InspectedFile[]) {
  const sdrItem = items.find((i) => isInspectedSdrJpeg(i));
  if (sdrItem) return appendSuffix(sdrItem.file.name, "-merge", "jpg");
  if (items[0]?.file.name) {
    return appendSuffix(items[0].file.name, "-merge", "jpg");
  }
  return "ultrahdr_bake_out.jpg";
}

function defaultMotionOutName(items: InspectedFile[]) {
  const photo =
    items.find((i) => i.kind === "jpeg") ||
    (items.length > 0 ? items[0] : null);
  if (photo?.file.name) {
    return appendSuffix(photo.file.name, "-motion", "jpg");
  }
  return "motionphoto.jpg";
}

function estimateOutputBytes(
  sdrSummary: JpegSummary | null,
  scale: number,
  gainmapQ: number,
  multichannel: boolean,
  engine: EngineKind,
): number | null {
  if (!sdrSummary) return null;
  const gmPixels =
    Math.max(1, Math.floor(sdrSummary.width / scale)) *
    Math.max(1, Math.floor(sdrSummary.height / scale));
  // Empirical bytes-per-pixel model calibrated on 3.5MP and 30MP camera photos
  const baseBpp =
    engine === "native"
      ? multichannel
        ? 0.21
        : 0.14
      : multichannel
        ? 0.39
        : 0.11;
  let qFactor: number;
  if (gainmapQ >= 98) {
    qFactor = 1.0 + (gainmapQ - 90) * 0.34;
  } else if (gainmapQ >= 90) {
    qFactor = 1.0 + (gainmapQ - 90) * 0.12;
  } else {
    qFactor = Math.max(0.25, 1.0 - (90 - gainmapQ) * 0.02);
  }
  const estGainMap = Math.round(gmPixels * baseBpp * qFactor);
  // Output base JPEG strips Lightroom edit history XMP (~20-40KB) but keeps scan data lossless
  return sdrSummary.primarySize + estGainMap;
}

async function inspectInputFile(file: File): Promise<InspectedFile> {
  let kind = detectMediaKind(file);
  const previewUrl = URL.createObjectURL(file);
  let summary: JpegSummary | null = null;
  let externalHdr: ProbedExternalHdr | null = null;
  if (kind === "jpeg" || kind === "png" || kind === "jxl") {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const extContainer = detectExternalHdrContainer(bytes);
      if (extContainer) {
        kind = extContainer;
        externalHdr = await probeExternalHdr(bytes);
      } else if (kind === "jpeg") {
        summary = inspectJpegSummary(bytes);
      }
    } catch {
      summary = null;
      externalHdr = null;
    }
  }
  return {
    id: `${file.name}-${file.size}-${file.lastModified}-${Math.random().toString(36).slice(2, 7)}`,
    file,
    kind,
    previewUrl,
    summary,
    externalHdr,
  };
}

function revokeInspectedList(list: InspectedFile[]) {
  for (const item of list) {
    URL.revokeObjectURL(item.previewUrl);
  }
}

function revokeOutputResult(res: OutputResult | null) {
  if (!res) return;
  URL.revokeObjectURL(res.url);
  if (res.gainMapUrl) URL.revokeObjectURL(res.gainMapUrl);
}

export default function App() {
  const { t, translateStatus, lang, setLang } = useI18n();
  const [mode, setMode] = React.useState<Mode>("bake");
  const [engine, setEngine] = React.useState<EngineKind>("native");
  const [status, setStatus] = React.useState<StatusEntry>({
    key: "statusIdle",
  });
  const [isRunning, setIsRunning] = React.useState(false);

  const [bakeItems, setBakeItems] = React.useState<InspectedFile[]>([]);
  const [motionItems, setMotionItems] = React.useState<InspectedFile[]>([]);
  const [bakeOutName, setBakeOutName] = React.useState("");
  const [motionOutName, setMotionOutName] = React.useState("");
  const [bakeDragOver, setBakeDragOver] = React.useState(false);
  const [motionDragOver, setMotionDragOver] = React.useState(false);

  const [bakeInputs, setBakeInputs] = React.useState({
    gainmapQ: 90,
    scale: 2,
    multichannel: true,
    targetPeak: "",
  });
  const [motionInputs, setMotionInputs] = React.useState({
    timestampUs: "",
  });

  const [bakeResult, setBakeResult] = React.useState<OutputResult | null>(null);
  const [motionResult, setMotionResult] = React.useState<OutputResult | null>(
    null,
  );
  const [bakePreviewTab, setBakePreviewTab] = React.useState<
    "output" | "gainmap"
  >("output");
  const [bakeLogs, setBakeLogs] = React.useState<string[]>([]);
  const [motionLogs, setMotionLogs] = React.useState<string[]>([]);
  const [showBakeLogs, setShowBakeLogs] = React.useState(false);
  const [showMotionLogs, setShowMotionLogs] = React.useState(false);
  const [brokenPreviewIds, setBrokenPreviewIds] = React.useState<Set<string>>(
    () => new Set(),
  );

  const bakeFileInputRef = React.useRef<HTMLInputElement | null>(null);
  const motionFileInputRef = React.useRef<HTMLInputElement | null>(null);
  const preparedPairKeyRef = React.useRef<string | null>(null);
  const bakeScaleRef = React.useRef<number>(bakeInputs.scale);
  bakeScaleRef.current = bakeInputs.scale;

  const activeRunRef = React.useRef<{
    mode: Mode;
    startedAt: number;
    engine: EngineKind;
    sdrBaselineSize: number | null;
  } | null>(null);

  const bakeDefaultOut = React.useMemo(
    () => defaultBakeOutName(bakeItems),
    [bakeItems],
  );
  const motionDefaultOut = React.useMemo(
    () => defaultMotionOutName(motionItems),
    [motionItems],
  );
  const resolvedStatus = React.useMemo(
    () => (status.key ? t(status.key, status.params) : status.text || ""),
    [status, t],
  );

  // Derive HDR / SDR inspection & pre-flight validation for Bake tab
  const bakeAnalysis = React.useMemo(() => {
    const hdrItem = bakeItems.find((i) => isInspectedHdr(i)) ?? null;
    const sdrItem = bakeItems.find((i) => isInspectedSdrJpeg(i)) ?? null;
    const hdrCount = bakeItems.filter((i) => isInspectedHdr(i)).length;
    let warning: string | null = null;
    if (bakeItems.length === 2) {
      const hdrDims = hdrItem ? inspectedDimensions(hdrItem) : null;
      const sdrDims = sdrItem ? inspectedDimensions(sdrItem) : null;
      if (hdrCount === 2) {
        warning = t("warnBothHdr");
      } else if (hdrCount === 0) {
        warning = t("warnNeitherHdr");
      } else if (!sdrItem) {
        warning = t("warnNeedSdrJpeg");
      } else if (
        hdrDims &&
        sdrDims &&
        (hdrDims.width !== sdrDims.width || hdrDims.height !== sdrDims.height)
      ) {
        warning = t("warnResMismatch", {
          a: `${hdrDims.width}×${hdrDims.height}`,
          b: `${sdrDims.width}×${sdrDims.height}`,
        });
      }
    }
    const sourcePeakNits =
      hdrItem?.summary?.gainMap?.targetPeakNits ??
      hdrItem?.externalHdr?.nominalPeakNits ??
      null;
    const gmW = sdrItem?.summary
      ? Math.max(1, Math.floor(sdrItem.summary.width / bakeInputs.scale))
      : null;
    const gmH = sdrItem?.summary
      ? Math.max(1, Math.floor(sdrItem.summary.height / bakeInputs.scale))
      : null;
    const estimatedBytes =
      !warning && sdrItem?.summary
        ? estimateOutputBytes(
            sdrItem.summary,
            bakeInputs.scale,
            bakeInputs.gainmapQ,
            bakeInputs.multichannel,
            engine,
          )
        : null;
    return {
      hdrItem,
      sdrItem,
      warning,
      sourcePeakNits,
      gmW,
      gmH,
      estimatedBytes,
    };
  }, [bakeItems, bakeInputs, engine, t]);

  const motionAnalysis = React.useMemo(() => {
    const photo = motionItems.find((i) => i.kind === "jpeg") ?? null;
    const video = motionItems.find((i) => i.kind === "video") ?? null;
    let warning: string | null = null;
    if (motionItems.length === 2 && (!photo || !video)) {
      warning = t("warnNeedPhotoAndVideo");
    }
    const estimatedBytes =
      photo && video ? photo.file.size + video.file.size + 1024 : null;
    return { photo, video, warning, estimatedBytes };
  }, [motionItems, t]);

  React.useEffect(() => {
    const appendLog = (runMode: Mode, line: string) => {
      if (runMode === "bake") {
        setBakeLogs((prev) => [...prev, line]);
      } else {
        setMotionLogs((prev) => [...prev, line]);
      }
    };

    worker.onmessage = (event: MessageEvent<WorkerStatus>) => {
      const { type, payload } = event.data;
      const runInfo = activeRunRef.current;
      const targetMode: Mode = runInfo?.mode ?? "bake";

      if (type === "status") {
        const key = statusKeyFromMessage(payload);
        const msg = key ? t(key) : translateStatus(payload);
        setStatus(key ? { key } : { text: msg });
        appendLog(targetMode, msg);
      } else if (type === "stdout") {
        appendLog(targetMode, payload);
      } else if (type === "stderr") {
        appendLog(targetMode, `${t("logErrorPrefix")} ${payload}`);
      } else if (type === "done") {
        const elapsedMs = runInfo ? performance.now() - runInfo.startedAt : 0;
        const bytes = new Uint8Array(payload.buffer);
        const blob = new Blob([bytes], { type: "image/jpeg" });
        const url = URL.createObjectURL(blob);
        const summary = inspectJpegSummary(bytes);
        const gainMapUrl = summary?.gainMap
          ? URL.createObjectURL(
              new Blob([summary.gainMap.bytes as BlobPart], {
                type: "image/jpeg",
              }),
            )
          : null;
        const result: OutputResult = {
          url,
          gainMapUrl,
          fileName: payload.fileName,
          bytes,
          size: bytes.byteLength,
          elapsedMs,
          engine: runInfo?.engine ?? "native",
          summary,
          sdrBaselineSize: runInfo?.sdrBaselineSize ?? null,
        };
        if (targetMode === "bake") {
          setBakeResult((prev) => {
            revokeOutputResult(prev);
            return result;
          });
          setBakePreviewTab("output");
        } else {
          setMotionResult((prev) => {
            revokeOutputResult(prev);
            return result;
          });
        }
        setStatus({ key: "statusDone" });
        setIsRunning(false);
        appendLog(targetMode, t("wroteFile", { file: payload.fileName }));
        activeRunRef.current = null;
      } else if (type === "error") {
        setStatus({ key: "statusError" });
        setIsRunning(false);
        if (targetMode === "bake") setShowBakeLogs(true);
        else setShowMotionLogs(true);
        appendLog(targetMode, `${t("logErrorPrefix")} ${payload}`);
        activeRunRef.current = null;
      }
    };
  }, [t, translateStatus]);

  const addBakeFiles = async (incoming: FileList | File[] | null) => {
    const raw = Array.from(incoming || []).filter((f) => f.size > 0);
    if (raw.length === 0) return;
    const inspected = await Promise.all(raw.slice(0, 2).map(inspectInputFile));
    setBakeItems((prev) => {
      if (inspected.length >= 2) {
        revokeInspectedList(prev);
        return inspected.slice(0, 2);
      }
      // Adding 1 file: keep existing first slot if < 2, else replace oldest
      if (prev.length < 2) {
        return [...prev, inspected[0]];
      }
      revokeInspectedList([prev[0]]);
      return [prev[1], inspected[0]];
    });
  };

  const removeBakeItem = (id: string) => {
    setBakeItems((prev) => {
      const target = prev.find((i) => i.id === id);
      if (target) revokeInspectedList([target]);
      return prev.filter((i) => i.id !== id);
    });
  };

  const clearBakeItems = () => {
    setBakeItems((prev) => {
      revokeInspectedList(prev);
      return [];
    });
  };

  const addMotionFiles = async (incoming: FileList | File[] | null) => {
    const raw = Array.from(incoming || []).filter((f) => f.size > 0);
    if (raw.length === 0) return;
    const inspected = await Promise.all(raw.slice(0, 2).map(inspectInputFile));
    setMotionItems((prev) => {
      if (inspected.length >= 2) {
        revokeInspectedList(prev);
        return inspected.slice(0, 2);
      }
      if (prev.length < 2) {
        return [...prev, inspected[0]];
      }
      // Replace the item with the same media kind if possible
      const sameIdx = prev.findIndex((p) => p.kind === inspected[0].kind);
      if (sameIdx >= 0) {
        revokeInspectedList([prev[sameIdx]]);
        const next = [...prev];
        next[sameIdx] = inspected[0];
        return next;
      }
      revokeInspectedList([prev[0]]);
      return [prev[1], inspected[0]];
    });
  };

  const removeMotionItem = (id: string) => {
    setMotionItems((prev) => {
      const target = prev.find((i) => i.id === id);
      if (target) revokeInspectedList([target]);
      return prev.filter((i) => i.id !== id);
    });
  };

  const clearMotionItems = () => {
    setMotionItems((prev) => {
      revokeInspectedList(prev);
      return [];
    });
  };

  const bakePairKey = React.useMemo(
    () =>
      bakeItems.length === 2 ? `${bakeItems[0].id}|${bakeItems[1].id}` : null,
    [bakeItems],
  );

  // Silently pre-decode the selected HDR+SDR pair in the background worker so clicking
  // Bake (or tweaking Q / scale / multichannel) runs with ~0 ms decode latency.
  React.useEffect(() => {
    if (!bakePairKey || bakeAnalysis.warning) {
      if (preparedPairKeyRef.current !== null) {
        preparedPairKeyRef.current = null;
        worker.postMessage({ type: "clear-bake-cache" });
      }
      return;
    }
    if (preparedPairKeyRef.current === bakePairKey) {
      return;
    }
    let cancelled = false;
    const selected = bakeItems.slice(0, 2).map((i) => i.file);
    void Promise.all(selected.map((f) => f.arrayBuffer())).then((buffers) => {
      if (cancelled) return;
      const files = selected.map((f, idx) => ({
        name: f.name || `input${idx + 1}.jpg`,
        buffer: buffers[idx],
      }));
      preparedPairKeyRef.current = bakePairKey;
      worker.postMessage(
        {
          type: "prepare-bake",
          pairKey: bakePairKey,
          files,
          scale: bakeScaleRef.current,
        },
        files.map((f) => f.buffer),
      );
    });
    return () => {
      cancelled = true;
    };
  }, [bakePairKey, bakeAnalysis.warning, bakeItems]);

  const handleBake = async () => {
    if (isRunning) return;
    if (bakeItems.length !== 2 || !bakePairKey) {
      setStatus({ key: "statusNeedTwoJpegs" });
      return;
    }
    setIsRunning(true);
    setBakeLogs([]);
    setStatus({ key: "statusPreparing" });
    activeRunRef.current = {
      mode: "bake",
      startedAt: performance.now(),
      engine,
      sdrBaselineSize: bakeAnalysis.sdrItem?.file.size ?? null,
    };

    const outName = (bakeOutName || "").trim() || bakeDefaultOut;
    const opts = {
      outName,
      gainmapQ: bakeInputs.gainmapQ,
      scale: bakeInputs.scale,
      multichannel: bakeInputs.multichannel,
      targetPeak: bakeInputs.targetPeak
        ? Number(bakeInputs.targetPeak)
        : undefined,
      engine,
    };

    if (preparedPairKeyRef.current === bakePairKey) {
      // Worker already holds the raw bytes and pre-decoded ImageBitmaps for this pair
      worker.postMessage({
        type: "bake",
        pairKey: bakePairKey,
        opts,
      });
      return;
    }

    const selected = bakeItems.slice(0, 2).map((i) => i.file);
    const buffers = await Promise.all(selected.map((f) => f.arrayBuffer()));
    const files = selected.map((f, idx) => ({
      name: f.name || `input${idx + 1}.jpg`,
      buffer: buffers[idx],
    }));
    preparedPairKeyRef.current = bakePairKey;
    worker.postMessage(
      {
        type: "bake",
        pairKey: bakePairKey,
        files,
        opts,
      },
      files.map((f) => f.buffer),
    );
  };

  const handleMotion = async () => {
    if (isRunning) return;
    if (motionItems.length !== 2) {
      setStatus({ key: "statusNeedPhotoVideo" });
      return;
    }
    setIsRunning(true);
    setMotionLogs([]);
    setStatus({ key: "statusPreparing" });
    activeRunRef.current = {
      mode: "motion",
      startedAt: performance.now(),
      engine,
      sdrBaselineSize: motionAnalysis.photo?.file.size ?? null,
    };

    const selected = motionItems.slice(0, 2).map((i) => i.file);
    const buffers = await Promise.all(selected.map((f) => f.arrayBuffer()));
    const files = selected.map((f, idx) => ({
      name: f.name || `file${idx + 1}`,
      buffer: buffers[idx],
    }));
    const outName = (motionOutName || "").trim() || motionDefaultOut;
    worker.postMessage(
      {
        type: "motion",
        files,
        opts: {
          outName,
          timestampUs: motionInputs.timestampUs
            ? Number(motionInputs.timestampUs)
            : undefined,
          engine,
        },
      },
      files.map((f) => f.buffer),
    );
  };

  const handleSendToMotion = async () => {
    if (!bakeResult) return;
    const bakedFile = new File(
      [bakeResult.bytes as BlobPart],
      bakeResult.fileName,
      { type: "image/jpeg" },
    );
    await addMotionFiles([bakedFile]);
    setMode("motion");
  };

  const applyPreset = (preset: "balanced" | "high" | "compact") => {
    if (preset === "balanced") {
      setBakeInputs((s) => ({
        ...s,
        scale: 2,
        gainmapQ: 90,
        multichannel: true,
      }));
    } else if (preset === "high") {
      setBakeInputs((s) => ({
        ...s,
        scale: 1,
        gainmapQ: 95,
        multichannel: true,
      }));
    } else {
      setBakeInputs((s) => ({
        ...s,
        scale: 2,
        gainmapQ: 85,
        multichannel: false,
      }));
    }
  };

  const activePreset =
    bakeInputs.scale === 2 &&
    bakeInputs.gainmapQ === 90 &&
    bakeInputs.multichannel
      ? "balanced"
      : bakeInputs.scale === 1 &&
          bakeInputs.gainmapQ === 95 &&
          bakeInputs.multichannel
        ? "high"
        : bakeInputs.scale === 2 &&
            bakeInputs.gainmapQ === 85 &&
            !bakeInputs.multichannel
          ? "compact"
          : null;

  return (
    <div className="mx-auto flex min-h-screen max-w-6xl flex-col gap-6 px-4 py-8 sm:px-6">
      {/* Header */}
      <header className="flex flex-col gap-4 border-b border-slate-800/80 pb-5 md:flex-row md:items-end md:justify-between">
        <div className="space-y-1">
          <div className="flex items-center gap-2">
            <span className="inline-flex items-center gap-1 rounded-full border border-sky-500/30 bg-sky-500/10 px-2.5 py-0.5 text-[11px] font-medium uppercase tracking-wider text-sky-300">
              <Sparkles className="h-3 w-3" />
              UltraHDR
            </span>
            <span className="text-xs text-slate-500">
              {engine === "native"
                ? t("statusUsesNative")
                : t("statusUsesShim")}
            </span>
          </div>
          <h1 className="text-2xl font-semibold tracking-tight text-white sm:text-3xl">
            {t("headerTitle")}
          </h1>
          <p className="text-sm text-slate-400">{t("headerSubtitle")}</p>
        </div>

        <div className="flex flex-wrap items-center gap-2.5">
          <div className="flex items-center gap-1.5">
            <Label
              className="text-xs text-slate-400"
              title={t("tooltipEngine")}
            >
              {t("engineLabel")}
            </Label>
            <Select
              aria-label={t("engineLabel")}
              value={engine}
              onChange={(e) => setEngine(e.target.value as EngineKind)}
              className="h-9 w-40 text-xs"
            >
              <option value="native">{t("engineNative")}</option>
              <option value="wasi">{t("engineWasi")}</option>
            </Select>
          </div>
          <div className="flex items-center gap-1.5">
            <Label className="text-xs text-slate-400">
              {t("languageLabel")}
            </Label>
            <Select
              aria-label={t("languageLabel")}
              value={lang}
              onChange={(e) => setLang(e.target.value as Lang)}
              className="h-9 w-28 text-xs"
            >
              {supportedLanguages.map((item) => (
                <option key={item.value} value={item.value}>
                  {item.label}
                </option>
              ))}
            </Select>
          </div>
          <a
            href="https://github.com/Enter-tainer/libultrahdr-rs"
            target="_blank"
            rel="noreferrer"
            className="inline-flex h-9 items-center gap-1.5 rounded-lg border border-slate-800 bg-slate-900/70 px-3 text-xs text-slate-200 transition hover:border-slate-700 hover:bg-slate-800"
            title="Open repository in GitHub"
          >
            <svg
              xmlns="http://www.w3.org/2000/svg"
              viewBox="0 0 24 24"
              fill="currentColor"
              className="h-3.5 w-3.5"
              aria-hidden
            >
              <path d="M12 .5a12 12 0 0 0-3.79 23.4c.6.11.82-.26.82-.58v-2.1c-3.34.73-4.04-1.61-4.04-1.61-.55-1.4-1.35-1.77-1.35-1.77-1.1-.76.08-.74.08-.74 1.22.09 1.86 1.25 1.86 1.25 1.08 1.85 2.83 1.32 3.52 1 .11-.78.42-1.32.76-1.62-2.66-.31-5.46-1.33-5.46-5.9 0-1.3.47-2.36 1.24-3.19-.12-.31-.54-1.55.12-3.22 0 0 1-.32 3.3 1.22a11.5 11.5 0 0 1 6 0c2.3-1.54 3.29-1.22 3.29-1.22.66 1.67.24 2.9.12 3.22.78.83 1.23 1.9 1.23 3.2 0 4.59-2.8 5.58-5.47 5.88.43.36.81 1.08.81 2.17v3.22c0 .32.21.7.82.58A12 12 0 0 0 12 .5Z" />
            </svg>
            {t("repoLink")}
          </a>
        </div>
      </header>

      <Tabs
        defaultValue="bake"
        value={mode}
        onValueChange={(v) => setMode(v as Mode)}
        className="w-full"
      >
        <div className="flex flex-wrap items-center justify-between gap-3">
          <TabsList className="bg-slate-900">
            <TabsTrigger value="bake">
              <Wand2 className="mr-2 h-4 w-4" />
              {t("tabBake")}
            </TabsTrigger>
            <TabsTrigger value="batch">
              <FolderOpen className="mr-2 h-4 w-4" />
              {t("tabBatch")}
            </TabsTrigger>
            <TabsTrigger value="motion">
              <Film className="mr-2 h-4 w-4" />
              {t("tabMotion")}
            </TabsTrigger>
          </TabsList>

          <div className="flex items-center gap-2 rounded-full border border-slate-800 bg-slate-900/60 px-3 py-1 text-xs text-slate-300">
            <span
              className={`h-2 w-2 rounded-full ${
                isRunning
                  ? "animate-pulse bg-amber-400"
                  : status.key === "statusError"
                    ? "bg-rose-400"
                    : status.key === "statusDone"
                      ? "bg-emerald-400"
                      : "bg-slate-500"
              }`}
            />
            <span className="text-slate-400">{t("statusLabel")}:</span>
            <span className="font-medium text-slate-100">{resolvedStatus}</span>
          </div>
        </div>

        {/* ===================== BAKE TAB ===================== */}
        <TabsContent value="bake">
          <Card>
            <CardHeader>
              <CardTitle>{t("bakeTitle")}</CardTitle>
              <CardDescription>{t("bakeDescription")}</CardDescription>
            </CardHeader>
            <CardContent className="grid gap-6 lg:grid-cols-12">
              {/* Left column: inputs & parameters */}
              <div className="space-y-4 lg:col-span-5">
                {/* Drag & Drop upload zone */}
                <div
                  onDragOver={(e) => {
                    e.preventDefault();
                    setBakeDragOver(true);
                  }}
                  onDragLeave={() => setBakeDragOver(false)}
                  onDrop={(e) => {
                    e.preventDefault();
                    setBakeDragOver(false);
                    void addBakeFiles(e.dataTransfer.files);
                  }}
                  onClick={() => bakeFileInputRef.current?.click()}
                  className={`flex cursor-pointer flex-col items-center justify-center gap-1.5 rounded-xl border border-dashed px-4 py-5 text-center transition ${
                    bakeDragOver
                      ? "border-sky-400 bg-sky-500/10"
                      : "border-slate-700 bg-slate-900/40 hover:border-slate-500 hover:bg-slate-900/70"
                  }`}
                >
                  <Upload className="h-5 w-5 text-sky-400" />
                  <p className="text-sm font-medium text-slate-200">
                    {t("dropBakeHint")}
                  </p>
                  <p className="text-xs text-slate-400">{t("dropBakeSub")}</p>
                  <input
                    ref={bakeFileInputRef}
                    type="file"
                    accept="image/jpeg,.jpg,.jpeg,image/png,.png,image/jxl,.jxl"
                    multiple
                    className="hidden"
                    onChange={(e) => {
                      void addBakeFiles(e.target.files);
                      e.target.value = "";
                    }}
                  />
                </div>

                {/* Inspected Input File Cards */}
                {bakeItems.length > 0 && (
                  <div className="space-y-2">
                    <div className="flex items-center justify-between text-xs text-slate-400">
                      <span>{bakeItems.length} / 2</span>
                      <button
                        type="button"
                        onClick={clearBakeItems}
                        className="text-slate-400 underline-offset-2 hover:text-slate-200 hover:underline"
                      >
                        {t("clearAll")}
                      </button>
                    </div>
                    <div className="space-y-2">
                      {bakeItems.map((item) => {
                        const isHdr = isInspectedHdr(item);
                        const ext = item.externalHdr;
                        const roleBadge = ext
                          ? externalHdrBadge(ext.container, ext.transfer)
                          : isHdr
                            ? t("roleHdr")
                            : t("roleSdr");
                        const badgeClass = ext
                          ? ext.isHdr
                            ? "bg-violet-500/20 text-violet-200"
                            : "bg-rose-500/20 text-rose-300"
                          : isHdr
                            ? "bg-amber-500/20 text-amber-300"
                            : "bg-sky-500/20 text-sky-300";
                        const previewBroken = brokenPreviewIds.has(item.id);
                        return (
                          <div
                            key={item.id}
                            className="flex items-center gap-3 rounded-lg border border-slate-800 bg-slate-950/60 p-2.5"
                          >
                            {previewBroken ? (
                              <div className="flex h-14 w-14 shrink-0 flex-col items-center justify-center rounded-md border border-slate-800 bg-slate-900 text-[10px] font-semibold uppercase text-violet-300">
                                <ImageIcon className="mb-0.5 h-4 w-4 text-violet-400" />
                                {ext ? ext.container : item.kind}
                              </div>
                            ) : (
                              <img
                                src={item.previewUrl}
                                alt={item.file.name}
                                onError={() =>
                                  setBrokenPreviewIds((prev) => {
                                    const next = new Set(prev);
                                    next.add(item.id);
                                    return next;
                                  })
                                }
                                className="h-14 w-14 shrink-0 rounded-md border border-slate-800 object-cover"
                              />
                            )}
                            <div className="min-w-0 flex-1 space-y-1">
                              <div className="flex items-center gap-1.5">
                                <span
                                  className={`shrink-0 rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ${badgeClass}`}
                                >
                                  {roleBadge}
                                </span>
                                <span className="truncate text-xs font-medium text-slate-100">
                                  {item.file.name}
                                </span>
                              </div>
                              <div className="flex flex-wrap gap-x-2 gap-y-0.5 text-[11px] text-slate-400">
                                <span>{formatBytes(item.file.size)}</span>
                                {item.summary && (
                                  <>
                                    <span>
                                      {item.summary.width}×{item.summary.height}{" "}
                                      (
                                      {formatMegapixels(
                                        item.summary.width,
                                        item.summary.height,
                                      )}
                                      )
                                    </span>
                                    <span>{item.summary.subsampling}</span>
                                    {item.summary.gamut && (
                                      <span>
                                        {gamutLabel(item.summary.gamut)}
                                      </span>
                                    )}
                                    {item.summary.gainMap && (
                                      <span className="text-amber-300/90">
                                        {item.summary.gainMap.targetPeakNits.toFixed(
                                          0,
                                        )}{" "}
                                        nits
                                      </span>
                                    )}
                                  </>
                                )}
                                {ext && (
                                  <>
                                    <span>
                                      {ext.width}×{ext.height} (
                                      {formatMegapixels(ext.width, ext.height)})
                                    </span>
                                    <span>{ext.bitDepth}-bit</span>
                                    <span>{gamutLabel(ext.gamut)}</span>
                                    {ext.isHdr && (
                                      <span className="text-amber-300/90">
                                        ~{ext.nominalPeakNits.toFixed(0)} nits
                                      </span>
                                    )}
                                  </>
                                )}
                              </div>
                            </div>
                            <button
                              type="button"
                              onClick={() => removeBakeItem(item.id)}
                              title={t("removeFile")}
                              className="rounded-md p-1 text-slate-400 hover:bg-slate-800 hover:text-slate-100"
                            >
                              <X className="h-4 w-4" />
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}

                {bakeAnalysis.warning && (
                  <div className="flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-200">
                    <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
                    <span>{bakeAnalysis.warning}</span>
                  </div>
                )}

                {/* Quick Presets */}
                <div className="space-y-1.5">
                  <Label className="text-xs text-slate-400">
                    {t("presetsLabel")}
                  </Label>
                  <div className="grid grid-cols-3 gap-2">
                    {(
                      [
                        ["balanced", "presetBalanced", "2× · Q90 · RGB"],
                        ["high", "presetHigh", "1× · Q95 · RGB"],
                        ["compact", "presetCompact", "2× · Q85 · Gray"],
                      ] as const
                    ).map(([id, labelKey, sub]) => (
                      <button
                        key={id}
                        type="button"
                        onClick={() => applyPreset(id)}
                        className={`rounded-lg border px-2.5 py-2 text-left transition ${
                          activePreset === id
                            ? "border-sky-400 bg-sky-500/15 text-white"
                            : "border-slate-800 bg-slate-950/40 text-slate-300 hover:border-slate-700 hover:bg-slate-900"
                        }`}
                      >
                        <div className="text-xs font-semibold">
                          {t(labelKey)}
                        </div>
                        <div className="text-[10px] text-slate-400">{sub}</div>
                      </button>
                    ))}
                  </div>
                </div>

                {/* Quality Slider */}
                <div className="space-y-1.5">
                  <div className="flex items-center justify-between">
                    <Label
                      className="text-xs"
                      title={t("tooltipGainmapQuality")}
                    >
                      {t("gainmapQuality")}
                    </Label>
                    <span className="rounded bg-slate-800 px-2 py-0.5 font-mono text-xs font-semibold text-sky-300">
                      Q{bakeInputs.gainmapQ}
                    </span>
                  </div>
                  <input
                    type="range"
                    min={50}
                    max={100}
                    step={1}
                    value={bakeInputs.gainmapQ}
                    onChange={(e) =>
                      setBakeInputs((s) => ({
                        ...s,
                        gainmapQ: Number(e.target.value),
                      }))
                    }
                    className="h-2 w-full cursor-pointer accent-sky-400"
                  />
                  {bakeInputs.gainmapQ >= 97 && (
                    <p className="text-[11px] text-amber-300/90">
                      {t("warnHighQ")}
                    </p>
                  )}
                </div>

                {/* Scale Segmented Buttons */}
                <div className="space-y-1.5">
                  <div className="flex items-center justify-between">
                    <Label className="text-xs" title={t("tooltipScale")}>
                      {t("scale")}
                    </Label>
                    {bakeAnalysis.gmW && bakeAnalysis.gmH && (
                      <span className="font-mono text-[11px] text-slate-400">
                        {bakeAnalysis.gmW}×{bakeAnalysis.gmH}
                      </span>
                    )}
                  </div>
                  <div className="grid grid-cols-3 gap-2">
                    {(
                      [
                        [1, "scaleFull"],
                        [2, "scaleHalf"],
                        [4, "scaleQuarter"],
                      ] as const
                    ).map(([val, key]) => (
                      <button
                        key={val}
                        type="button"
                        onClick={() =>
                          setBakeInputs((s) => ({ ...s, scale: val }))
                        }
                        className={`rounded-lg border py-1.5 text-xs font-medium transition ${
                          bakeInputs.scale === val
                            ? "border-sky-400 bg-sky-500/15 text-white"
                            : "border-slate-800 bg-slate-950/40 text-slate-300 hover:border-slate-700"
                        }`}
                      >
                        {t(key)}
                      </button>
                    ))}
                  </div>
                </div>

                {/* Multi-channel + Target Peak + Output Name */}
                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-1">
                    <Label className="text-xs" title={t("tooltipTargetPeak")}>
                      {t("targetPeak")}
                    </Label>
                    <Input
                      type="number"
                      placeholder={
                        bakeAnalysis.sourcePeakNits
                          ? t("targetPeakAutoWithVal", {
                              nits: Math.round(bakeAnalysis.sourcePeakNits),
                            })
                          : t("targetPeakPlaceholder")
                      }
                      value={bakeInputs.targetPeak}
                      onChange={(e) =>
                        setBakeInputs((s) => ({
                          ...s,
                          targetPeak: e.target.value,
                        }))
                      }
                      className="h-9 text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">{t("outputName")}</Label>
                    <Input
                      value={bakeOutName}
                      placeholder={bakeDefaultOut}
                      onChange={(e) => setBakeOutName(e.target.value)}
                      className="h-9 text-xs"
                    />
                  </div>
                </div>

                <label
                  htmlFor="mc"
                  className="flex cursor-pointer items-center justify-between rounded-lg border border-slate-800 bg-slate-950/40 px-3 py-2"
                  title={t("tooltipMultichannel")}
                >
                  <span className="text-xs text-slate-200">
                    {t("multichannel")}
                  </span>
                  <input
                    id="mc"
                    type="checkbox"
                    checked={bakeInputs.multichannel}
                    onChange={(e) =>
                      setBakeInputs((s) => ({
                        ...s,
                        multichannel: e.target.checked,
                      }))
                    }
                    className="h-4 w-4 rounded border-slate-600 bg-slate-900 accent-sky-400"
                  />
                </label>

                {/* Run button + Live Estimated Size */}
                <div className="space-y-2 pt-1">
                  {bakeAnalysis.estimatedBytes !== null && (
                    <div className="flex items-center justify-between rounded-lg bg-slate-950/70 px-3 py-1.5 text-xs">
                      <span className="text-slate-400">{t("estOutput")}</span>
                      <span className="font-mono font-medium text-slate-200">
                        ~{formatBytes(bakeAnalysis.estimatedBytes)}
                      </span>
                    </div>
                  )}
                  <Button
                    onClick={() => void handleBake()}
                    disabled={
                      isRunning ||
                      bakeItems.length !== 2 ||
                      Boolean(bakeAnalysis.warning)
                    }
                    className="w-full gap-2"
                  >
                    {isRunning ? (
                      <>
                        <Loader2 className="h-4 w-4 animate-spin" />
                        {t("running")}
                      </>
                    ) : (
                      <>
                        <Wand2 className="h-4 w-4" />
                        {t("runBake")}
                      </>
                    )}
                  </Button>
                </div>
              </div>

              {/* Right column: Result breakdown, Preview, Download, Logs */}
              <div className="flex flex-col gap-4 lg:col-span-7">
                {bakeResult ? (
                  <div className="space-y-4 rounded-xl border border-slate-800 bg-slate-950/50 p-4">
                    {/* Metrics Grid */}
                    <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricTotal")}
                        </div>
                        <div className="mt-0.5 font-mono text-base font-semibold text-white">
                          {formatBytes(bakeResult.size)}
                        </div>
                        {bakeResult.sdrBaselineSize !== null && (
                          <div className="text-[10px] text-emerald-300/90">
                            {t("deltaVsSdr", {
                              delta: formatDelta(
                                bakeResult.size - bakeResult.sdrBaselineSize,
                                bakeResult.sdrBaselineSize,
                              ),
                            })}
                          </div>
                        )}
                      </div>

                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricTime")}
                        </div>
                        <div className="mt-0.5 font-mono text-base font-semibold text-sky-300">
                          {formatDuration(bakeResult.elapsedMs)}
                        </div>
                        <div className="text-[10px] text-slate-400">
                          {bakeResult.engine === "native"
                            ? t("statusUsesNative")
                            : t("statusUsesShim")}
                        </div>
                      </div>

                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricBase")}
                        </div>
                        <div className="mt-0.5 font-mono text-sm font-semibold text-slate-100">
                          {bakeResult.summary
                            ? formatBytes(bakeResult.summary.primarySize)
                            : "—"}
                        </div>
                        <div className="text-[10px] text-slate-400">
                          {bakeResult.summary
                            ? `${bakeResult.summary.width}×${bakeResult.summary.height} · ${bakeResult.summary.subsampling}`
                            : ""}
                        </div>
                      </div>

                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricGainMap")}
                        </div>
                        <div className="mt-0.5 font-mono text-sm font-semibold text-amber-300">
                          {bakeResult.summary?.gainMap
                            ? formatBytes(bakeResult.summary.gainMap.size)
                            : "—"}
                        </div>
                        <div className="text-[10px] text-slate-400">
                          {bakeResult.summary?.gainMap
                            ? `${bakeResult.summary.gainMap.width}×${bakeResult.summary.gainMap.height} · ${bakeResult.summary.gainMap.subsampling} · ${bakeResult.summary.gainMap.targetPeakNits.toFixed(0)} nits`
                            : ""}
                        </div>
                      </div>
                    </div>

                    {/* Action Bar */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      {bakeResult.gainMapUrl && (
                        <div className="inline-flex rounded-lg border border-slate-800 bg-slate-900 p-0.5 text-xs">
                          <button
                            type="button"
                            onClick={() => setBakePreviewTab("output")}
                            className={`rounded-md px-2.5 py-1 transition ${
                              bakePreviewTab === "output"
                                ? "bg-slate-800 font-medium text-white"
                                : "text-slate-400 hover:text-slate-200"
                            }`}
                          >
                            {t("previewOutput")}
                          </button>
                          <button
                            type="button"
                            onClick={() => setBakePreviewTab("gainmap")}
                            className={`rounded-md px-2.5 py-1 transition ${
                              bakePreviewTab === "gainmap"
                                ? "bg-slate-800 font-medium text-white"
                                : "text-slate-400 hover:text-slate-200"
                            }`}
                          >
                            {t("previewGainMap")}
                          </button>
                        </div>
                      )}

                      <div className="flex flex-wrap items-center gap-2">
                        <button
                          type="button"
                          onClick={() => void handleSendToMotion()}
                          className="inline-flex h-9 items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-900 px-3 text-xs font-medium text-slate-200 transition hover:bg-slate-800"
                        >
                          <Film className="h-3.5 w-3.5" />
                          {t("sendToMotion")}
                          <ArrowRight className="h-3.5 w-3.5" />
                        </button>
                        <a
                          href={bakeResult.url}
                          download={bakeResult.fileName}
                          className="inline-flex h-9 items-center gap-1.5 rounded-lg bg-primary px-3.5 text-xs font-semibold text-primary-foreground transition hover:brightness-105"
                        >
                          <Download className="h-3.5 w-3.5" />
                          {t("download")} ({formatBytes(bakeResult.size)})
                        </a>
                      </div>
                    </div>

                    {/* Image Preview */}
                    <div className="overflow-hidden rounded-lg border border-slate-800 bg-black/50">
                      <img
                        src={
                          bakePreviewTab === "gainmap" && bakeResult.gainMapUrl
                            ? bakeResult.gainMapUrl
                            : bakeResult.url
                        }
                        alt={t("outputAlt")}
                        className="mx-auto max-h-[460px] w-auto object-contain"
                      />
                    </div>
                  </div>
                ) : (
                  <div className="flex min-h-[320px] flex-1 flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-slate-800 bg-slate-950/30 p-8 text-center">
                    <ImageIcon className="h-8 w-8 text-slate-600" />
                    <p className="text-sm font-medium text-slate-300">
                      {t("outputEmptyTitle")}
                    </p>
                    <p className="max-w-sm text-xs text-slate-500">
                      {t("outputEmptyDesc")}
                    </p>
                  </div>
                )}

                {/* Collapsible Logs */}
                <div className="rounded-lg border border-slate-800/80 bg-slate-950/40">
                  <button
                    type="button"
                    onClick={() => setShowBakeLogs((v) => !v)}
                    className="flex w-full items-center justify-between px-3 py-2 text-xs text-slate-400 hover:text-slate-200"
                  >
                    <span>
                      {t("logsToggle")} ({bakeLogs.length})
                    </span>
                    {showBakeLogs ? (
                      <ChevronUp className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5" />
                    )}
                  </button>
                  {showBakeLogs && (
                    <pre className="max-h-40 overflow-auto border-t border-slate-800/80 p-3 font-mono text-[11px] leading-relaxed text-slate-300">
                      {bakeLogs.length > 0
                        ? bakeLogs.join("\n")
                        : t("logsPlaceholder")}
                    </pre>
                  )}
                </div>
              </div>
            </CardContent>
          </Card>
        </TabsContent>

        {/* ===================== MOTION PHOTO TAB ===================== */}
        <TabsContent value="motion">
          <Card>
            <CardHeader>
              <CardTitle>{t("motionTitle")}</CardTitle>
              <CardDescription>{t("motionDescription")}</CardDescription>
            </CardHeader>
            <CardContent className="grid gap-6 lg:grid-cols-12">
              <div className="space-y-4 lg:col-span-5">
                <div
                  onDragOver={(e) => {
                    e.preventDefault();
                    setMotionDragOver(true);
                  }}
                  onDragLeave={() => setMotionDragOver(false)}
                  onDrop={(e) => {
                    e.preventDefault();
                    setMotionDragOver(false);
                    void addMotionFiles(e.dataTransfer.files);
                  }}
                  onClick={() => motionFileInputRef.current?.click()}
                  className={`flex cursor-pointer flex-col items-center justify-center gap-1.5 rounded-xl border border-dashed px-4 py-5 text-center transition ${
                    motionDragOver
                      ? "border-sky-400 bg-sky-500/10"
                      : "border-slate-700 bg-slate-900/40 hover:border-slate-500 hover:bg-slate-900/70"
                  }`}
                >
                  <Upload className="h-5 w-5 text-sky-400" />
                  <p className="text-sm font-medium text-slate-200">
                    {t("dropMotionHint")}
                  </p>
                  <p className="text-xs text-slate-400">{t("dropMotionSub")}</p>
                  <input
                    ref={motionFileInputRef}
                    type="file"
                    accept="image/jpeg,.jpg,.jpeg,video/mp4,video/quicktime,video/*"
                    multiple
                    className="hidden"
                    onChange={(e) => {
                      void addMotionFiles(e.target.files);
                      e.target.value = "";
                    }}
                  />
                </div>

                {motionItems.length > 0 && (
                  <div className="space-y-2">
                    <div className="flex items-center justify-between text-xs text-slate-400">
                      <span>{motionItems.length} / 2</span>
                      <button
                        type="button"
                        onClick={clearMotionItems}
                        className="text-slate-400 underline-offset-2 hover:text-slate-200 hover:underline"
                      >
                        {t("clearAll")}
                      </button>
                    </div>
                    <div className="space-y-2">
                      {motionItems.map((item) => (
                        <div
                          key={item.id}
                          className="flex items-center gap-3 rounded-lg border border-slate-800 bg-slate-950/60 p-2.5"
                        >
                          {item.kind === "video" ? (
                            <video
                              src={item.previewUrl}
                              muted
                              playsInline
                              className="h-14 w-14 shrink-0 rounded-md border border-slate-800 object-cover"
                            />
                          ) : (
                            <img
                              src={item.previewUrl}
                              alt={item.file.name}
                              className="h-14 w-14 shrink-0 rounded-md border border-slate-800 object-cover"
                            />
                          )}
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex items-center gap-1.5">
                              <span
                                className={`shrink-0 rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ${
                                  item.kind === "video"
                                    ? "bg-violet-500/20 text-violet-300"
                                    : item.summary?.hasGainMap
                                      ? "bg-amber-500/20 text-amber-300"
                                      : "bg-sky-500/20 text-sky-300"
                                }`}
                              >
                                {item.kind === "video"
                                  ? t("roleVideo")
                                  : item.summary?.hasGainMap
                                    ? t("rolePhotoUhdr")
                                    : t("rolePhoto")}
                              </span>
                              <span className="truncate text-xs font-medium text-slate-100">
                                {item.file.name}
                              </span>
                            </div>
                            <div className="flex flex-wrap gap-x-2 text-[11px] text-slate-400">
                              <span>{formatBytes(item.file.size)}</span>
                              {item.summary && (
                                <>
                                  <span>
                                    {item.summary.width}×{item.summary.height}
                                  </span>
                                  <span>{item.summary.subsampling}</span>
                                </>
                              )}
                            </div>
                          </div>
                          <button
                            type="button"
                            onClick={() => removeMotionItem(item.id)}
                            title={t("removeFile")}
                            className="rounded-md p-1 text-slate-400 hover:bg-slate-800 hover:text-slate-100"
                          >
                            <X className="h-4 w-4" />
                          </button>
                        </div>
                      ))}
                    </div>
                  </div>
                )}

                {motionAnalysis.warning && (
                  <div className="flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-200">
                    <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
                    <span>{motionAnalysis.warning}</span>
                  </div>
                )}

                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-1">
                    <Label className="text-xs" title={t("tooltipTimestamp")}>
                      {t("timestamp")}
                    </Label>
                    <Input
                      type="number"
                      placeholder={t("timestampPlaceholder")}
                      value={motionInputs.timestampUs}
                      onChange={(e) =>
                        setMotionInputs((s) => ({
                          ...s,
                          timestampUs: e.target.value,
                        }))
                      }
                      className="h-9 text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">{t("outputName")}</Label>
                    <Input
                      value={motionOutName}
                      placeholder={motionDefaultOut}
                      onChange={(e) => setMotionOutName(e.target.value)}
                      className="h-9 text-xs"
                    />
                  </div>
                </div>

                <div className="space-y-2 pt-1">
                  {motionAnalysis.estimatedBytes !== null && (
                    <div className="flex items-center justify-between rounded-lg bg-slate-950/70 px-3 py-1.5 text-xs">
                      <span className="text-slate-400">{t("estOutput")}</span>
                      <span className="font-mono font-medium text-slate-200">
                        ~{formatBytes(motionAnalysis.estimatedBytes)}
                      </span>
                    </div>
                  )}
                  <Button
                    onClick={() => void handleMotion()}
                    disabled={
                      isRunning ||
                      motionItems.length !== 2 ||
                      Boolean(motionAnalysis.warning)
                    }
                    className="w-full gap-2"
                  >
                    {isRunning ? (
                      <>
                        <Loader2 className="h-4 w-4 animate-spin" />
                        {t("running")}
                      </>
                    ) : (
                      <>
                        <Film className="h-4 w-4" />
                        {t("buildMotion")}
                      </>
                    )}
                  </Button>
                </div>
              </div>

              <div className="flex flex-col gap-4 lg:col-span-7">
                {motionResult ? (
                  <div className="space-y-4 rounded-xl border border-slate-800 bg-slate-950/50 p-4">
                    <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricTotal")}
                        </div>
                        <div className="mt-0.5 font-mono text-base font-semibold text-white">
                          {formatBytes(motionResult.size)}
                        </div>
                      </div>
                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricTime")}
                        </div>
                        <div className="mt-0.5 font-mono text-base font-semibold text-sky-300">
                          {formatDuration(motionResult.elapsedMs)}
                        </div>
                      </div>
                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricGainMap")}
                        </div>
                        <div className="mt-0.5 font-mono text-sm font-semibold text-amber-300">
                          {motionResult.summary?.gainMap
                            ? formatBytes(motionResult.summary.gainMap.size)
                            : "—"}
                        </div>
                      </div>
                      <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 p-2.5">
                        <div className="text-[11px] text-slate-400">
                          {t("metricVideo")}
                        </div>
                        <div className="mt-0.5 font-mono text-sm font-semibold text-violet-300">
                          {motionResult.summary?.videoSize
                            ? formatBytes(motionResult.summary.videoSize)
                            : "—"}
                        </div>
                      </div>
                    </div>

                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-xs text-slate-300">
                        {motionResult.fileName}
                      </span>
                      <a
                        href={motionResult.url}
                        download={motionResult.fileName}
                        className="inline-flex h-9 shrink-0 items-center gap-1.5 rounded-lg bg-primary px-3.5 text-xs font-semibold text-primary-foreground transition hover:brightness-105"
                      >
                        <Download className="h-3.5 w-3.5" />
                        {t("download")} ({formatBytes(motionResult.size)})
                      </a>
                    </div>

                    <div className="overflow-hidden rounded-lg border border-slate-800 bg-black/50">
                      <img
                        src={motionResult.url}
                        alt={t("motionAlt")}
                        className="mx-auto max-h-[460px] w-auto object-contain"
                      />
                    </div>
                  </div>
                ) : (
                  <div className="flex min-h-[320px] flex-1 flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-slate-800 bg-slate-950/30 p-8 text-center">
                    <Film className="h-8 w-8 text-slate-600" />
                    <p className="text-sm font-medium text-slate-300">
                      {t("motionEmptyTitle")}
                    </p>
                    <p className="max-w-sm text-xs text-slate-500">
                      {t("motionEmptyDesc")}
                    </p>
                  </div>
                )}

                <div className="rounded-lg border border-slate-800/80 bg-slate-950/40">
                  <button
                    type="button"
                    onClick={() => setShowMotionLogs((v) => !v)}
                    className="flex w-full items-center justify-between px-3 py-2 text-xs text-slate-400 hover:text-slate-200"
                  >
                    <span>
                      {t("logsToggle")} ({motionLogs.length})
                    </span>
                    {showMotionLogs ? (
                      <ChevronUp className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5" />
                    )}
                  </button>
                  {showMotionLogs && (
                    <pre className="max-h-40 overflow-auto border-t border-slate-800/80 p-3 font-mono text-[11px] leading-relaxed text-slate-300">
                      {motionLogs.length > 0
                        ? motionLogs.join("\n")
                        : t("logsPlaceholder")}
                    </pre>
                  )}
                </div>
              </div>
            </CardContent>
          </Card>
        </TabsContent>

        {/* ===================== BATCH FOLDER TAB ===================== */}
        <TabsContent value="batch">
          <BatchFolderTab engine={engine} />
        </TabsContent>
      </Tabs>
    </div>
  );
}
