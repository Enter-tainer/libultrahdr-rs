import React from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Download,
  FolderInput,
  FolderOpen,
  HardDrive,
  History,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Square,
  Trash2,
  XCircle,
} from "lucide-react";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "./ui/card";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Label } from "./ui/label";
import { useI18n } from "../lib/i18n";
import { externalHdrBadge, gamutLabel } from "../native";
import {
  collectExistingFileNames,
  ensureReadWritePermission,
  extractDroppedDirectoryHandle,
  loadLastDirHandle,
  pickDirectoryHandle,
  readEntryBytes,
  saveLastDirHandle,
  scanDirectoryHandle,
  scanFallbackFileList,
  supportsFileSystemAccess,
  triggerBrowserDownload,
  writeOutputToDirectory,
  type BatchPair,
  type BatchScanReport,
  type FsDirectoryHandle,
} from "../lib/batchScanner";
import type { EngineKind, WorkerStatus } from "../types/worker";

type RowStatus =
  | { kind: "ready" }
  | { kind: "skipped" }
  | { kind: "queued" }
  | { kind: "baking" }
  | { kind: "done"; size: number; elapsedMs: number }
  | { kind: "failed"; error: string };

interface BatchRow {
  pair: BatchPair;
  selected: boolean;
  status: RowStatus;
  /** Retained only in fallback (non-FSAA) mode for manual re-download. */
  fallbackBytes?: Uint8Array;
}

interface BatchFolderTabProps {
  engine: EngineKind;
}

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

export function BatchFolderTab({ engine }: BatchFolderTabProps) {
  const { t } = useI18n();
  const fsaaSupported = React.useMemo(() => supportsFileSystemAccess(), []);

  const [report, setReport] = React.useState<BatchScanReport | null>(null);
  const [outputDirHandle, setOutputDirHandle] =
    React.useState<FsDirectoryHandle | null>(null);
  const [rows, setRows] = React.useState<BatchRow[]>([]);
  const [skipExisting, setSkipExisting] = React.useState(true);
  const [dragOver, setDragOver] = React.useState(false);

  const [bakeOpts, setBakeOpts] = React.useState({
    gainmapQ: 90,
    scale: 2,
    multichannel: true,
    targetPeak: "",
  });

  const [isScanning, setIsScanning] = React.useState(false);
  const [scanProgress, setScanProgress] = React.useState<{
    done: number;
    total: number;
  } | null>(null);

  const [isRunning, setIsRunning] = React.useState(false);
  const [runProgress, setRunProgress] = React.useState<{
    done: number;
    total: number;
    currentName: string;
  } | null>(null);

  const [logs, setLogs] = React.useState<string[]>([]);
  const [showLogs, setShowLogs] = React.useState(false);
  const [lastDirHandle, setLastDirHandle] =
    React.useState<FsDirectoryHandle | null>(null);
  const [errorBanner, setErrorBanner] = React.useState<string | null>(null);

  const cancelRef = React.useRef(false);
  const workerRef = React.useRef<Worker | null>(null);
  const fallbackInputRef = React.useRef<HTMLInputElement | null>(null);

  React.useEffect(() => {
    const w = new Worker(new URL("../worker.ts", import.meta.url), {
      type: "module",
    });
    workerRef.current = w;
    return () => {
      w.terminate();
      workerRef.current = null;
    };
  }, []);

  React.useEffect(() => {
    if (!fsaaSupported) return;
    let active = true;
    void loadLastDirHandle().then((h) => {
      if (active && h) setLastDirHandle(h);
    });
    return () => {
      active = false;
    };
  }, [fsaaSupported]);

  const appendLog = React.useCallback((line: string) => {
    setLogs((prev) => [...prev.slice(-300), line]);
  }, []);

  const applyReport = React.useCallback(
    (nextReport: BatchScanReport, skip: boolean) => {
      setReport(nextReport);
      setRows(
        nextReport.pairs.map((pair) => {
          const isSkipped = skip && pair.alreadyExported;
          return {
            pair,
            selected: !isSkipped,
            status: isSkipped ? { kind: "skipped" } : { kind: "ready" },
          };
        }),
      );
      setRunProgress(null);
      setErrorBanner(null);
    },
    [],
  );

  const runDirectoryScan = React.useCallback(
    async (
      dirHandle: FsDirectoryHandle,
      outHandle: FsDirectoryHandle | null,
    ) => {
      setIsScanning(true);
      setErrorBanner(null);
      setScanProgress({ done: 0, total: 0 });
      try {
        const scanned = await scanDirectoryHandle(
          dirHandle,
          outHandle,
          (done, total) => setScanProgress({ done, total }),
        );
        applyReport(scanned, skipExisting);
        void saveLastDirHandle(dirHandle);
        setLastDirHandle(dirHandle);
        appendLog(
          `Scanned "${scanned.folderName}": ${scanned.pairs.length} pairs, ${scanned.skippedExistingCount} existing, ${scanned.ignoredOutputsCount} ignored outputs.`,
        );
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setErrorBanner(msg);
        appendLog(`[err] Scan failed: ${msg}`);
      } finally {
        setIsScanning(false);
        setScanProgress(null);
      }
    },
    [applyReport, appendLog, skipExisting],
  );

  const handleOpenFolder = async () => {
    if (isRunning || isScanning) return;
    if (fsaaSupported) {
      try {
        const handle = await pickDirectoryHandle("readwrite");
        if (!handle) return;
        await runDirectoryScan(handle, outputDirHandle);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setErrorBanner(msg);
      }
    } else {
      fallbackInputRef.current?.click();
    }
  };

  const handleReopenLast = async () => {
    if (!lastDirHandle || isRunning || isScanning) return;
    try {
      const granted = await ensureReadWritePermission(lastDirHandle);
      if (!granted) {
        setErrorBanner(t("batchPermDenied"));
        return;
      }
      await runDirectoryScan(lastDirHandle, outputDirHandle);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorBanner(msg);
    }
  };

  const handleFallbackFiles = async (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0 || isRunning || isScanning) return;
    setIsScanning(true);
    setErrorBanner(null);
    setScanProgress({ done: 0, total: 0 });
    try {
      const scanned = await scanFallbackFileList(fileList, (done, total) =>
        setScanProgress({ done, total }),
      );
      setOutputDirHandle(null);
      applyReport(scanned, skipExisting);
      appendLog(
        `Scanned "${scanned.folderName}" (download mode): ${scanned.pairs.length} pairs, ${scanned.skippedExistingCount} existing.`,
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorBanner(msg);
    } finally {
      setIsScanning(false);
      setScanProgress(null);
    }
  };

  const handleDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    setDragOver(false);
    if (isRunning || isScanning) return;
    if (fsaaSupported) {
      const dirHandle = await extractDroppedDirectoryHandle(e.dataTransfer);
      if (dirHandle) {
        await runDirectoryScan(dirHandle, outputDirHandle);
        return;
      }
    }
    if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
      await handleFallbackFiles(e.dataTransfer.files);
    }
  };

  const handlePickOutputDir = async () => {
    if (!fsaaSupported || isRunning || isScanning) return;
    try {
      const handle = await pickDirectoryHandle("readwrite");
      if (!handle) return;
      setOutputDirHandle(handle);
      if (report?.dirHandle) {
        const existing = await collectExistingFileNames(handle);
        setRows((prev) =>
          prev.map((row) => {
            const exists = existing.has(row.pair.outputName.toLowerCase());
            const updatedPair = { ...row.pair, alreadyExported: exists };
            if (row.status.kind === "ready" || row.status.kind === "skipped") {
              const isSkipped = skipExisting && exists;
              return {
                ...row,
                pair: updatedPair,
                selected: !isSkipped,
                status: isSkipped ? { kind: "skipped" } : { kind: "ready" },
              };
            }
            return { ...row, pair: updatedPair };
          }),
        );
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorBanner(msg);
    }
  };

  const handleResetOutputDir = async () => {
    if (isRunning || isScanning) return;
    setOutputDirHandle(null);
    if (report?.dirHandle) {
      const existing = await collectExistingFileNames(report.dirHandle);
      setRows((prev) =>
        prev.map((row) => {
          const exists = existing.has(row.pair.outputName.toLowerCase());
          const updatedPair = { ...row.pair, alreadyExported: exists };
          if (row.status.kind === "ready" || row.status.kind === "skipped") {
            const isSkipped = skipExisting && exists;
            return {
              ...row,
              pair: updatedPair,
              selected: !isSkipped,
              status: isSkipped ? { kind: "skipped" } : { kind: "ready" },
            };
          }
          return { ...row, pair: updatedPair };
        }),
      );
    }
  };

  const handleRescan = async () => {
    if (!report?.dirHandle || isRunning || isScanning) return;
    await runDirectoryScan(report.dirHandle, outputDirHandle);
  };

  const handleClear = () => {
    if (isRunning || isScanning) return;
    setReport(null);
    setRows([]);
    setRunProgress(null);
    setErrorBanner(null);
  };

  const handleToggleSkipExisting = (checked: boolean) => {
    if (isRunning) return;
    setSkipExisting(checked);
    setRows((prev) =>
      prev.map((row) => {
        if (
          (row.status.kind === "ready" || row.status.kind === "skipped") &&
          row.pair.alreadyExported
        ) {
          return {
            ...row,
            selected: !checked,
            status: checked ? { kind: "skipped" } : { kind: "ready" },
          };
        }
        return row;
      }),
    );
  };

  const toggleRow = (index: number, checked: boolean) => {
    if (isRunning) return;
    setRows((prev) =>
      prev.map((row, i) => {
        if (i !== index) return row;
        let nextStatus = row.status;
        if (
          (row.status.kind === "ready" || row.status.kind === "skipped") &&
          row.pair.alreadyExported
        ) {
          nextStatus = checked ? { kind: "ready" } : { kind: "skipped" };
        }
        return { ...row, selected: checked, status: nextStatus };
      }),
    );
  };

  const selectPending = () => {
    if (isRunning) return;
    setRows((prev) =>
      prev.map((row) => ({
        ...row,
        selected: !row.pair.alreadyExported,
        status:
          row.status.kind === "ready" || row.status.kind === "skipped"
            ? row.pair.alreadyExported
              ? { kind: "skipped" }
              : { kind: "ready" }
            : row.status,
      })),
    );
  };

  const selectAll = () => {
    if (isRunning) return;
    setRows((prev) =>
      prev.map((row) => ({
        ...row,
        selected: true,
        status: row.status.kind === "skipped" ? { kind: "ready" } : row.status,
      })),
    );
  };

  const selectNone = () => {
    if (isRunning) return;
    setRows((prev) =>
      prev.map((row) => ({
        ...row,
        selected: false,
        status:
          row.status.kind === "ready" && row.pair.alreadyExported
            ? { kind: "skipped" }
            : row.status,
      })),
    );
  };

  const bakeOneViaWorker = React.useCallback(
    async (
      pair: BatchPair,
    ): Promise<{ bytes: Uint8Array; elapsedMs: number }> => {
      const worker = workerRef.current;
      if (!worker) throw new Error("Worker unavailable");

      const t0 = performance.now();
      const [sdrBuf, hdrBuf] = await Promise.all([
        readEntryBytes(pair.sdr),
        readEntryBytes(pair.hdr),
      ]);

      return new Promise((resolve, reject) => {
        const onMessage = (ev: MessageEvent<WorkerStatus>) => {
          const msg = ev.data;
          if (msg.type === "stdout") {
            appendLog(msg.payload);
          } else if (msg.type === "stderr") {
            appendLog(`[err] ${msg.payload}`);
          } else if (msg.type === "done") {
            cleanup();
            resolve({
              bytes: new Uint8Array(msg.payload.buffer),
              elapsedMs: performance.now() - t0,
            });
          } else if (msg.type === "error") {
            cleanup();
            reject(new Error(msg.payload));
          }
        };
        const onError = (err: ErrorEvent) => {
          cleanup();
          reject(new Error(err.message || "Worker error"));
        };
        const cleanup = () => {
          worker.removeEventListener("message", onMessage);
          worker.removeEventListener("error", onError);
        };

        worker.addEventListener("message", onMessage);
        worker.addEventListener("error", onError);

        worker.postMessage(
          {
            type: "bake",
            files: [
              { name: pair.sdr.name, buffer: sdrBuf },
              { name: pair.hdr.name, buffer: hdrBuf },
            ],
            opts: {
              outName: pair.outputName,
              gainmapQ: bakeOpts.gainmapQ,
              scale: bakeOpts.scale,
              multichannel: bakeOpts.multichannel,
              targetPeak: bakeOpts.targetPeak
                ? Number(bakeOpts.targetPeak)
                : undefined,
              engine,
            },
          },
          [sdrBuf, hdrBuf],
        );
      });
    },
    [appendLog, bakeOpts, engine],
  );

  const handleStartOrStop = async () => {
    if (isRunning) {
      cancelRef.current = true;
      appendLog("Cancellation requested — stopping after current photo…");
      return;
    }

    const targets = rows
      .map((row, idx) => ({ row, idx }))
      .filter(({ row }) => row.selected);
    if (targets.length === 0) return;

    const targetDir = outputDirHandle ?? report?.dirHandle ?? null;
    if (targetDir) {
      const ok = await ensureReadWritePermission(targetDir);
      if (!ok) {
        setErrorBanner(t("batchPermDenied"));
        return;
      }
    }

    cancelRef.current = false;
    setIsRunning(true);
    setErrorBanner(null);
    setRunProgress({
      done: 0,
      total: targets.length,
      currentName: targets[0].row.pair.sdr.name,
    });

    const selectedIdxSet = new Set(targets.map((x) => x.idx));
    setRows((prev) =>
      prev.map((row, i) =>
        selectedIdxSet.has(i) ? { ...row, status: { kind: "queued" } } : row,
      ),
    );

    let completed = 0;
    for (const { row, idx } of targets) {
      if (cancelRef.current) break;

      setRunProgress({
        done: completed,
        total: targets.length,
        currentName: row.pair.sdr.name,
      });
      setRows((prev) =>
        prev.map((r, i) =>
          i === idx ? { ...r, status: { kind: "baking" } } : r,
        ),
      );

      try {
        const { bytes, elapsedMs } = await bakeOneViaWorker(row.pair);
        if (targetDir) {
          await writeOutputToDirectory(targetDir, row.pair.outputName, bytes);
          appendLog(
            `Wrote ${row.pair.outputName} (${formatBytes(bytes.length)}) in ${formatDuration(elapsedMs)}`,
          );
        } else {
          triggerBrowserDownload(row.pair.outputName, bytes);
          appendLog(
            `Downloaded ${row.pair.outputName} (${formatBytes(bytes.length)}) in ${formatDuration(elapsedMs)}`,
          );
        }

        completed++;
        setRows((prev) =>
          prev.map((r, i) =>
            i === idx
              ? {
                  ...r,
                  selected: false,
                  pair: { ...r.pair, alreadyExported: true },
                  status: { kind: "done", size: bytes.length, elapsedMs },
                  fallbackBytes: targetDir ? undefined : bytes,
                }
              : r,
          ),
        );
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        completed++;
        appendLog(`[err] ${row.pair.sdr.name}: ${msg}`);
        setRows((prev) =>
          prev.map((r, i) =>
            i === idx ? { ...r, status: { kind: "failed", error: msg } } : r,
          ),
        );
      }
    }

    // Revert any unstarted queued rows after cancellation
    if (cancelRef.current) {
      setRows((prev) =>
        prev.map((r) =>
          r.status.kind === "queued"
            ? {
                ...r,
                status:
                  skipExisting && r.pair.alreadyExported
                    ? { kind: "skipped" }
                    : { kind: "ready" },
              }
            : r,
        ),
      );
    }

    setRunProgress({
      done: completed,
      total: targets.length,
      currentName: "",
    });
    setIsRunning(false);
    cancelRef.current = false;
  };

  const applyPreset = (preset: "balanced" | "high" | "compact") => {
    if (preset === "balanced") {
      setBakeOpts((s) => ({
        ...s,
        scale: 2,
        gainmapQ: 90,
        multichannel: true,
      }));
    } else if (preset === "high") {
      setBakeOpts((s) => ({
        ...s,
        scale: 1,
        gainmapQ: 95,
        multichannel: true,
      }));
    } else {
      setBakeOpts((s) => ({
        ...s,
        scale: 2,
        gainmapQ: 85,
        multichannel: false,
      }));
    }
  };

  const activePreset =
    bakeOpts.scale === 2 && bakeOpts.gainmapQ === 90 && bakeOpts.multichannel
      ? "balanced"
      : bakeOpts.scale === 1 &&
          bakeOpts.gainmapQ === 95 &&
          bakeOpts.multichannel
        ? "high"
        : bakeOpts.scale === 2 &&
            bakeOpts.gainmapQ === 85 &&
            !bakeOpts.multichannel
          ? "compact"
          : null;

  const selectedCount = rows.filter((r) => r.selected).length;
  const pendingCount = rows.filter((r) => !r.pair.alreadyExported).length;
  const existingCount = rows.filter((r) => r.pair.alreadyExported).length;
  const isDirectWrite = Boolean(outputDirHandle || report?.dirHandle);

  const progressPct = runProgress
    ? runProgress.total > 0
      ? Math.round((runProgress.done / runProgress.total) * 100)
      : 0
    : scanProgress && scanProgress.total > 0
      ? Math.round((scanProgress.done / scanProgress.total) * 100)
      : 0;

  return (
    <Card>
      <CardHeader className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div>
          <CardTitle>{t("batchTitle")}</CardTitle>
          <CardDescription>{t("batchDescription")}</CardDescription>
        </div>
        {report && (
          <div className="flex flex-wrap items-center gap-2">
            <span className="inline-flex items-center gap-1.5 rounded-full border border-slate-700/80 bg-slate-900/80 px-2.5 py-1 text-xs text-slate-200">
              <FolderOpen className="h-3.5 w-3.5 text-sky-400" />
              <span className="max-w-[180px] truncate font-medium">
                {report.folderName}
              </span>
            </span>
            <span
              className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px] font-medium ${
                isDirectWrite
                  ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-300"
                  : "border-amber-500/30 bg-amber-500/10 text-amber-300"
              }`}
            >
              <HardDrive className="h-3 w-3" />
              {isDirectWrite ? t("batchWriteDirect") : t("batchWriteDownload")}
            </span>
          </div>
        )}
      </CardHeader>

      <CardContent className="space-y-5">
        {/* Hidden fallback directory input */}
        <input
          ref={fallbackInputRef}
          type="file"
          multiple
          // @ts-expect-error webkitdirectory is a non-standard attribute supported across browsers
          webkitdirectory=""
          className="hidden"
          onChange={(e) => {
            void handleFallbackFiles(e.target.files);
            e.target.value = "";
          }}
        />

        {/* Top Action Strip */}
        <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-slate-800/80 bg-slate-900/40 px-3.5 py-2.5">
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="button"
              disabled={isRunning || isScanning}
              onClick={() => void handleOpenFolder()}
              className="h-8 border border-slate-700 bg-slate-800 px-3 text-xs font-medium text-slate-100 hover:bg-slate-700"
            >
              <FolderOpen className="mr-1.5 h-3.5 w-3.5 text-sky-400" />
              {t("batchSelectFolder")}
            </Button>

            {fsaaSupported && (
              <div className="flex items-center gap-1">
                <Button
                  type="button"
                  disabled={isRunning || isScanning}
                  onClick={() => void handlePickOutputDir()}
                  title={
                    outputDirHandle
                      ? outputDirHandle.name
                      : t("batchOutSameAsSdr")
                  }
                  className="h-8 border border-slate-700/80 bg-transparent px-3 text-xs font-medium text-slate-200 hover:bg-slate-800"
                >
                  <FolderInput className="mr-1.5 h-3.5 w-3.5 text-slate-400" />
                  <span className="max-w-[160px] truncate">
                    {outputDirHandle
                      ? `${t("batchOutPrefix")}: ${outputDirHandle.name}`
                      : t("batchOutSameAsSdr")}
                  </span>
                </Button>
                {outputDirHandle && (
                  <Button
                    type="button"
                    disabled={isRunning || isScanning}
                    onClick={() => void handleResetOutputDir()}
                    title={t("batchResetOutDir")}
                    className="h-8 bg-transparent px-2 text-xs text-slate-400 hover:bg-slate-800 hover:text-slate-100"
                  >
                    <RotateCcw className="h-3.5 w-3.5" />
                  </Button>
                )}
              </div>
            )}

            {report?.dirHandle && (
              <Button
                type="button"
                disabled={isRunning || isScanning}
                onClick={() => void handleRescan()}
                className="h-8 border border-slate-700/80 bg-transparent px-3 text-xs font-medium text-slate-200 hover:bg-slate-800"
              >
                <RefreshCw
                  className={`mr-1.5 h-3.5 w-3.5 ${isScanning ? "animate-spin" : ""}`}
                />
                {t("batchRescan")}
              </Button>
            )}

            {report && (
              <Button
                type="button"
                disabled={isRunning || isScanning}
                onClick={handleClear}
                className="h-8 bg-transparent px-2.5 text-xs font-medium text-slate-400 hover:bg-slate-800 hover:text-slate-100"
              >
                <Trash2 className="mr-1.5 h-3.5 w-3.5" />
                {t("clearAll")}
              </Button>
            )}
          </div>

          <Button
            type="button"
            disabled={!isRunning && (selectedCount === 0 || isScanning)}
            onClick={() => void handleStartOrStop()}
            className={`h-8 min-w-[140px] px-3.5 text-xs ${
              isRunning ? "bg-rose-600 text-white hover:bg-rose-500" : ""
            }`}
          >
            {isRunning ? (
              <>
                <Square className="mr-1.5 h-3.5 w-3.5 fill-current" />
                {t("batchStop")}
              </>
            ) : (
              <>
                <Play className="mr-1.5 h-3.5 w-3.5 fill-current" />
                {t("batchStart", { count: selectedCount })}
              </>
            )}
          </Button>
        </div>

        {!fsaaSupported && (
          <div className="flex items-center gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200">
            <AlertTriangle className="h-4 w-4 shrink-0 text-amber-400" />
            <span>{t("batchFsaaNotice")}</span>
          </div>
        )}

        {errorBanner && (
          <div className="flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            <XCircle className="h-4 w-4 shrink-0 text-rose-400" />
            <span>{errorBanner}</span>
          </div>
        )}

        {/* Main 12-column grid */}
        <div className="grid gap-6 lg:grid-cols-12">
          {/* Left column: Parameters & Stats */}
          <div className="space-y-4 lg:col-span-4">
            {/* Presets */}
            <div className="space-y-2">
              <Label className="text-xs text-slate-400">
                {t("presetsLabel")}
              </Label>
              <div className="grid grid-cols-3 gap-1.5">
                {(
                  [
                    ["balanced", t("presetBalanced")],
                    ["high", t("presetHigh")],
                    ["compact", t("presetCompact")],
                  ] as const
                ).map(([key, label]) => (
                  <button
                    key={key}
                    type="button"
                    disabled={isRunning}
                    onClick={() => applyPreset(key)}
                    className={`rounded-lg border px-2 py-2 text-xs font-medium transition ${
                      activePreset === key
                        ? "border-sky-500/60 bg-sky-500/15 text-sky-200"
                        : "border-slate-800 bg-slate-900/50 text-slate-300 hover:border-slate-700 hover:bg-slate-900"
                    } disabled:opacity-50`}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>

            {/* Core Parameters */}
            <div className="space-y-4 rounded-xl border border-slate-800/80 bg-slate-900/40 p-4">
              {/* Scale */}
              <div className="space-y-1.5">
                <Label className="text-xs text-slate-300">{t("scale")}</Label>
                <div className="grid grid-cols-3 gap-1.5">
                  {(
                    [
                      [1, t("scaleFull")],
                      [2, t("scaleHalf")],
                      [4, t("scaleQuarter")],
                    ] as const
                  ).map(([val, label]) => (
                    <button
                      key={val}
                      type="button"
                      disabled={isRunning}
                      onClick={() => setBakeOpts((s) => ({ ...s, scale: val }))}
                      className={`rounded-lg border px-2 py-1.5 text-xs transition ${
                        bakeOpts.scale === val
                          ? "border-sky-500/60 bg-sky-500/15 font-medium text-sky-200"
                          : "border-slate-800 bg-slate-950/50 text-slate-400 hover:border-slate-700 hover:text-slate-200"
                      } disabled:opacity-50`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>

              {/* Quality */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <Label className="text-xs text-slate-300">
                    {t("gainmapQuality")}
                  </Label>
                  <span className="font-mono text-xs font-medium text-sky-300">
                    Q{bakeOpts.gainmapQ}
                  </span>
                </div>
                <input
                  type="range"
                  min={50}
                  max={100}
                  step={1}
                  disabled={isRunning}
                  value={bakeOpts.gainmapQ}
                  onChange={(e) =>
                    setBakeOpts((s) => ({
                      ...s,
                      gainmapQ: Number(e.target.value),
                    }))
                  }
                  className="h-1.5 w-full cursor-pointer accent-sky-400 disabled:opacity-50"
                />
              </div>

              {/* Multichannel */}
              <label className="flex cursor-pointer items-center justify-between gap-2 text-xs text-slate-200">
                <span>{t("multichannel")}</span>
                <input
                  type="checkbox"
                  disabled={isRunning}
                  checked={bakeOpts.multichannel}
                  onChange={(e) =>
                    setBakeOpts((s) => ({
                      ...s,
                      multichannel: e.target.checked,
                    }))
                  }
                  className="h-4 w-4 rounded border-slate-700 bg-slate-950 accent-sky-500"
                />
              </label>

              {/* Target Peak */}
              <div className="space-y-1.5">
                <Label className="text-xs text-slate-300">
                  {t("targetPeak")}
                </Label>
                <Input
                  type="number"
                  min={100}
                  max={10000}
                  step={50}
                  disabled={isRunning}
                  value={bakeOpts.targetPeak}
                  onChange={(e) =>
                    setBakeOpts((s) => ({ ...s, targetPeak: e.target.value }))
                  }
                  placeholder={t("targetPeakPlaceholder")}
                  className="h-8 text-xs"
                />
              </div>
            </div>

            {/* Skip Existing Card */}
            <label className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border border-slate-800/80 bg-slate-900/50 p-3.5 transition hover:border-slate-700">
              <div className="space-y-0.5">
                <div className="text-xs font-medium text-slate-100">
                  {t("batchSkipExisting")}
                </div>
                <p className="text-[11px] leading-relaxed text-slate-400">
                  {t("batchSkipExistingDesc")}
                </p>
              </div>
              <input
                type="checkbox"
                disabled={isRunning}
                checked={skipExisting}
                onChange={(e) => handleToggleSkipExisting(e.target.checked)}
                className="mt-0.5 h-4 w-4 shrink-0 rounded border-slate-700 bg-slate-950 accent-sky-500"
              />
            </label>

            {/* 2x2 Stats Grid */}
            <div className="grid grid-cols-2 gap-2.5">
              <div className="rounded-xl border border-slate-800/80 bg-slate-950/50 p-3">
                <div className="text-[11px] text-slate-400">
                  {t("batchStatPairs")}
                </div>
                <div className="mt-0.5 font-mono text-lg font-semibold text-slate-100">
                  {rows.length}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800/80 bg-slate-950/50 p-3">
                <div className="text-[11px] text-slate-400">
                  {t("batchStatPending")}
                </div>
                <div className="mt-0.5 font-mono text-lg font-semibold text-sky-300">
                  {pendingCount}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800/80 bg-slate-950/50 p-3">
                <div className="text-[11px] text-slate-400">
                  {t("batchStatSkipped")}
                </div>
                <div className="mt-0.5 font-mono text-lg font-semibold text-emerald-300">
                  {existingCount}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800/80 bg-slate-950/50 p-3">
                <div className="text-[11px] text-slate-400">
                  {t("batchStatIgnored")}
                </div>
                <div className="mt-0.5 font-mono text-lg font-semibold text-slate-400">
                  {report?.ignoredOutputsCount ?? 0}
                </div>
              </div>
            </div>
          </div>

          {/* Right column: Queue & Progress */}
          <div className="flex flex-col gap-3 lg:col-span-8">
            {!report ? (
              <div
                onDragOver={(e) => {
                  e.preventDefault();
                  setDragOver(true);
                }}
                onDragLeave={() => setDragOver(false)}
                onDrop={(e) => void handleDrop(e)}
                className={`flex min-h-[420px] flex-1 flex-col items-center justify-center gap-4 rounded-2xl border border-dashed p-8 text-center transition ${
                  dragOver
                    ? "border-sky-400 bg-sky-500/10"
                    : "border-slate-700/80 bg-slate-950/40 hover:border-slate-600"
                }`}
              >
                <div className="flex h-12 w-12 items-center justify-center rounded-2xl border border-slate-800 bg-slate-900 text-sky-400">
                  {isScanning ? (
                    <Loader2 className="h-6 w-6 animate-spin" />
                  ) : (
                    <FolderOpen className="h-6 w-6" />
                  )}
                </div>
                <div className="max-w-md space-y-1.5">
                  <p className="text-sm font-medium text-slate-100">
                    {isScanning ? t("batchScanning") : t("batchDropHint")}
                  </p>
                  <p className="text-xs leading-relaxed text-slate-400">
                    {t("batchDropSub")}
                  </p>
                </div>

                {!isScanning && (
                  <div className="flex flex-wrap items-center justify-center gap-2.5 pt-1">
                    <Button
                      type="button"
                      onClick={() => void handleOpenFolder()}
                      className="h-9 px-4 text-xs"
                    >
                      <FolderOpen className="mr-1.5 h-4 w-4" />
                      {t("batchSelectFolder")}
                    </Button>
                    {fsaaSupported && lastDirHandle && (
                      <Button
                        type="button"
                        onClick={() => void handleReopenLast()}
                        className="h-9 border border-slate-700 bg-slate-900 px-3.5 text-xs font-medium text-slate-200 hover:bg-slate-800"
                      >
                        <History className="mr-1.5 h-3.5 w-3.5" />
                        {t("batchReopenLast", { name: lastDirHandle.name })}
                      </Button>
                    )}
                  </div>
                )}

                {isScanning && scanProgress && scanProgress.total > 0 && (
                  <div className="w-full max-w-xs space-y-1.5">
                    <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-800">
                      <div
                        className="h-full bg-sky-500 transition-all"
                        style={{ width: `${progressPct}%` }}
                      />
                    </div>
                    <p className="font-mono text-[11px] text-slate-400">
                      {scanProgress.done} / {scanProgress.total}
                    </p>
                  </div>
                )}
              </div>
            ) : (
              <>
                {/* Queue Toolbar */}
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={isRunning || rows.length === 0}
                      onClick={selectPending}
                      className="rounded-md px-2 py-1 text-slate-300 transition hover:bg-slate-800 hover:text-white disabled:opacity-40"
                    >
                      {t("batchSelectPending")}
                    </button>
                    <button
                      type="button"
                      disabled={isRunning || rows.length === 0}
                      onClick={selectAll}
                      className="rounded-md px-2 py-1 text-slate-300 transition hover:bg-slate-800 hover:text-white disabled:opacity-40"
                    >
                      {t("batchSelectAll")}
                    </button>
                    <button
                      type="button"
                      disabled={isRunning || rows.length === 0}
                      onClick={selectNone}
                      className="rounded-md px-2 py-1 text-slate-300 transition hover:bg-slate-800 hover:text-white disabled:opacity-40"
                    >
                      {t("batchSelectNone")}
                    </button>
                  </div>
                  <div className="text-slate-400">
                    {t("batchSelectedSummary", {
                      selected: selectedCount,
                      total: rows.length,
                    })}
                    {report.unpairedCount > 0 && (
                      <span className="ml-2 text-slate-500">
                        ·{" "}
                        {t("batchUnpairedCount", {
                          count: report.unpairedCount,
                        })}
                      </span>
                    )}
                  </div>
                </div>

                {/* Progress Bar */}
                {(isScanning || runProgress) && (
                  <div className="space-y-1.5 rounded-xl border border-slate-800/80 bg-slate-900/50 px-3.5 py-2.5">
                    <div className="flex items-center justify-between text-xs">
                      <span className="truncate text-slate-200">
                        {isScanning
                          ? t("batchScanning")
                          : runProgress?.currentName
                            ? t("batchProcessingItem", {
                                name: runProgress.currentName,
                              })
                            : t("batchFinished")}
                      </span>
                      <span className="shrink-0 font-mono text-slate-400">
                        {isScanning && scanProgress
                          ? `${scanProgress.done}/${scanProgress.total}`
                          : runProgress
                            ? `${runProgress.done}/${runProgress.total} (${progressPct}%)`
                            : ""}
                      </span>
                    </div>
                    <div className="h-2 w-full overflow-hidden rounded-full bg-slate-800">
                      <div
                        className={`h-full transition-all duration-200 ${
                          !isRunning && !isScanning
                            ? "bg-emerald-500"
                            : "bg-sky-500"
                        }`}
                        style={{ width: `${progressPct}%` }}
                      />
                    </div>
                  </div>
                )}

                {/* Queue List */}
                {rows.length === 0 ? (
                  <div className="flex min-h-[300px] flex-col items-center justify-center gap-2 rounded-xl border border-slate-800 bg-slate-950/40 p-8 text-center">
                    <FolderOpen className="h-8 w-8 text-slate-600" />
                    <p className="text-sm font-medium text-slate-300">
                      {t("batchNoPairsTitle")}
                    </p>
                    <p className="max-w-sm text-xs text-slate-500">
                      {t("batchNoPairsDesc")}
                    </p>
                  </div>
                ) : (
                  <div
                    onDragOver={(e) => {
                      e.preventDefault();
                      setDragOver(true);
                    }}
                    onDragLeave={() => setDragOver(false)}
                    onDrop={(e) => void handleDrop(e)}
                    className={`max-h-[540px] overflow-y-auto divide-y divide-slate-800/60 rounded-xl border bg-slate-950/40 transition ${
                      dragOver ? "border-sky-400" : "border-slate-800"
                    }`}
                  >
                    {rows.map((row, idx) => {
                      const info = row.pair.sdr.info;
                      const hdrInfo = row.pair.hdr.info;
                      const gamutStr = info.gamut
                        ? gamutLabel(info.gamut)
                        : "Unknown";
                      const hdrFormatBadge =
                        hdrInfo.hdrContainer && hdrInfo.hdrTransfer
                          ? externalHdrBadge(
                              hdrInfo.hdrContainer,
                              hdrInfo.hdrTransfer,
                            )
                          : null;
                      return (
                        <div
                          key={row.pair.id}
                          className="flex items-center justify-between gap-3 px-3.5 py-2.5 transition hover:bg-slate-900/60"
                        >
                          <div className="flex min-w-0 items-center gap-3">
                            <input
                              type="checkbox"
                              disabled={isRunning}
                              checked={row.selected}
                              onChange={(e) => toggleRow(idx, e.target.checked)}
                              className="h-4 w-4 shrink-0 cursor-pointer rounded border-slate-700 bg-slate-950 accent-sky-500 disabled:cursor-not-allowed disabled:opacity-50"
                            />
                            <div className="min-w-0">
                              <div className="flex items-center gap-2">
                                <span className="truncate text-sm font-medium text-slate-100">
                                  {row.pair.sdr.name}
                                </span>
                                {hdrFormatBadge && (
                                  <span className="shrink-0 rounded bg-violet-500/20 px-1.5 py-0.5 text-[10px] font-semibold text-violet-200">
                                    {hdrFormatBadge}
                                  </span>
                                )}
                                <span
                                  className={`shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium ${
                                    row.pair.matchedByDocId
                                      ? "bg-sky-500/15 text-sky-300"
                                      : "bg-amber-500/15 text-amber-300"
                                  }`}
                                >
                                  {row.pair.matchedByDocId
                                    ? "DocID"
                                    : t("batchMatchStem")}
                                </span>
                              </div>
                              <div className="mt-0.5 truncate text-xs text-slate-400">
                                {info.width}×{info.height} · {gamutStr} ·{" "}
                                {info.subsampling} · → {row.pair.outputName}
                              </div>
                            </div>
                          </div>

                          <div className="flex shrink-0 items-center gap-2">
                            {row.status.kind === "ready" &&
                              (row.pair.alreadyExported ? (
                                <span className="rounded-full border border-amber-500/40 bg-amber-500/15 px-2.5 py-0.5 text-[11px] font-medium text-amber-300">
                                  {t("batchStatusOverwrite")}
                                </span>
                              ) : (
                                <span className="rounded-full border border-slate-700 bg-slate-800/80 px-2.5 py-0.5 text-[11px] text-slate-300">
                                  {t("batchStatusReady")}
                                </span>
                              ))}

                            {row.status.kind === "skipped" && (
                              <span className="rounded-full border border-slate-800 bg-slate-900/60 px-2.5 py-0.5 text-[11px] text-slate-500">
                                {t("batchStatusSkipped")}
                              </span>
                            )}

                            {row.status.kind === "queued" && (
                              <span className="rounded-full border border-sky-500/30 bg-sky-500/10 px-2.5 py-0.5 text-[11px] text-sky-300">
                                {t("batchStatusQueued")}
                              </span>
                            )}

                            {row.status.kind === "baking" && (
                              <span className="inline-flex items-center gap-1 rounded-full border border-sky-500/40 bg-sky-500/20 px-2.5 py-0.5 text-[11px] font-medium text-sky-200">
                                <Loader2 className="h-3 w-3 animate-spin" />
                                {t("batchStatusBaking")}
                              </span>
                            )}

                            {row.status.kind === "done" && (
                              <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/15 px-2.5 py-0.5 text-[11px] font-medium text-emerald-300">
                                <CheckCircle2 className="h-3 w-3" />
                                {t("batchStatusDone")} ·{" "}
                                {formatBytes(row.status.size)} ·{" "}
                                {formatDuration(row.status.elapsedMs)}
                              </span>
                            )}

                            {row.status.kind === "failed" && (
                              <span
                                title={row.status.error}
                                className="inline-flex items-center gap-1 rounded-full border border-rose-500/40 bg-rose-500/15 px-2.5 py-0.5 text-[11px] font-medium text-rose-300"
                              >
                                <XCircle className="h-3 w-3" />
                                {t("batchStatusFailed")}
                              </span>
                            )}

                            {row.fallbackBytes && (
                              <button
                                type="button"
                                onClick={() =>
                                  triggerBrowserDownload(
                                    row.pair.outputName,
                                    row.fallbackBytes!,
                                  )
                                }
                                title={t("download")}
                                className="rounded-md p-1 text-slate-400 transition hover:bg-slate-800 hover:text-slate-100"
                              >
                                <Download className="h-3.5 w-3.5" />
                              </button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </>
            )}

            {/* Collapsible Logs */}
            <div className="rounded-lg border border-slate-800/80 bg-slate-950/40">
              <button
                type="button"
                onClick={() => setShowLogs((v) => !v)}
                className="flex w-full items-center justify-between px-3 py-2 text-xs text-slate-400 hover:text-slate-200"
              >
                <span>
                  {t("logsToggle")} ({logs.length})
                </span>
                {showLogs ? (
                  <ChevronUp className="h-3.5 w-3.5" />
                ) : (
                  <ChevronDown className="h-3.5 w-3.5" />
                )}
              </button>
              {showLogs && (
                <pre className="max-h-40 overflow-auto border-t border-slate-800/80 p-3 font-mono text-[11px] leading-relaxed text-slate-300">
                  {logs.length > 0 ? logs.join("\n") : t("logsPlaceholder")}
                </pre>
              )}
            </div>
          </div>
        </div>
      </CardContent>
    </Card>
  );
}
