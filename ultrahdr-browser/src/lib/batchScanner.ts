import {
  detectExternalHdrContainer,
  inspectJpegHeaderQuick,
  probeExternalHdr,
  type QuickJpegInfo,
} from "../native";

// Minimal File System Access API types (no external @types dependency needed).
export interface FsPermissionDescriptor {
  mode?: "read" | "readwrite";
}

export interface FsHandleBase {
  readonly kind: "file" | "directory";
  readonly name: string;
  queryPermission?: (
    descriptor?: FsPermissionDescriptor,
  ) => Promise<PermissionState>;
  requestPermission?: (
    descriptor?: FsPermissionDescriptor,
  ) => Promise<PermissionState>;
}

export interface FsWritableStream {
  write(data: BufferSource | Blob | string): Promise<void>;
  close(): Promise<void>;
}

export interface FsFileHandle extends FsHandleBase {
  readonly kind: "file";
  getFile(): Promise<File>;
  createWritable(): Promise<FsWritableStream>;
}

export interface FsDirectoryHandle extends FsHandleBase {
  readonly kind: "directory";
  values(): AsyncIterableIterator<FsFileHandle | FsDirectoryHandle>;
  getFileHandle(
    name: string,
    options?: { create?: boolean },
  ): Promise<FsFileHandle>;
}

interface WindowWithFsaa extends Window {
  showDirectoryPicker?: (options?: {
    id?: string;
    mode?: "read" | "readwrite";
    startIn?: "desktop" | "documents" | "downloads" | "pictures";
  }) => Promise<FsDirectoryHandle>;
}

export type BatchSourceMode = "fsaa" | "fallback";

export interface BatchImageEntry {
  name: string;
  file?: File;
  handle?: FsFileHandle;
  info: QuickJpegInfo;
}

export interface BatchPair {
  id: string;
  sdr: BatchImageEntry;
  hdr: BatchImageEntry;
  outputName: string;
  alreadyExported: boolean;
  matchedByDocId: boolean;
}

export interface BatchScanReport {
  folderName: string;
  sourceMode: BatchSourceMode;
  dirHandle: FsDirectoryHandle | null;
  pairs: BatchPair[];
  ignoredOutputsCount: number;
  skippedExistingCount: number;
  unpairedCount: number;
  invalidCount: number;
}

const HEADER_PREFIX_BYTES = 256 * 1024;
const SCAN_CONCURRENCY = 8;

const IDB_NAME = "ultrahdr-studio-fs";
const IDB_STORE = "handles";
const IDB_LAST_DIR_KEY = "last-input-dir";

export function supportsFileSystemAccess(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof (window as WindowWithFsaa).showDirectoryPicker === "function"
  );
}

export async function pickDirectoryHandle(
  mode: "read" | "readwrite" = "readwrite",
): Promise<FsDirectoryHandle | null> {
  const picker = (window as WindowWithFsaa).showDirectoryPicker;
  if (!picker) return null;
  try {
    return await picker({ id: "ultrahdr-batch", mode });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") {
      return null;
    }
    throw err;
  }
}

export async function extractDroppedDirectoryHandle(
  dataTransfer: DataTransfer,
): Promise<FsDirectoryHandle | null> {
  const items = Array.from(dataTransfer.items || []);
  for (const item of items) {
    const withHandle = item as DataTransferItem & {
      getAsFileSystemHandle?: () => Promise<FsHandleBase | null>;
    };
    if (typeof withHandle.getAsFileSystemHandle === "function") {
      try {
        const handle = await withHandle.getAsFileSystemHandle();
        if (handle && handle.kind === "directory") {
          return handle as FsDirectoryHandle;
        }
      } catch {
        // Ignore non-directory or unsupported item
      }
    }
  }
  return null;
}

export function isJpegName(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.endsWith(".jpg") || lower.endsWith(".jpeg");
}

export function isExternalHdrName(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.endsWith(".png") || lower.endsWith(".jxl");
}

export function isSupportedBatchImageName(name: string): boolean {
  return isJpegName(name) || isExternalHdrName(name);
}

function splitStemExt(name: string): { stem: string; ext: string } {
  const dot = name.lastIndexOf(".");
  if (dot > 0 && dot < name.length - 1) {
    return { stem: name.slice(0, dot), ext: name.slice(dot) };
  }
  return { stem: name, ext: ".jpg" };
}

export function isExportedOutputName(name: string): boolean {
  const { stem } = splitStemExt(name);
  const lower = stem.toLowerCase();
  return lower.endsWith("-merge") || lower.endsWith("-motion");
}

export function computeOutputFileName(sdrName: string): string {
  const { stem, ext } = splitStemExt(sdrName);
  const outExt =
    ext.toLowerCase() === ".jpeg" || ext.toLowerCase() === ".jpg"
      ? ext
      : ".jpg";
  return `${stem}-merge${outExt}`;
}

const STEM_STRIP_SUFFIXES = [
  "-hdr-2",
  "_hdr_2",
  "-hdr",
  "_hdr",
  "-pq",
  "_pq",
  "-hlg",
  "_hlg",
  "-linear",
  "_linear",
  "-sdr",
  "_sdr",
  "-2",
];

export function normalizeStemFallback(name: string): string {
  let stem = splitStemExt(name).stem.toLowerCase();
  let changed = true;
  while (changed) {
    changed = false;
    for (const suffix of STEM_STRIP_SUFFIXES) {
      if (stem.endsWith(suffix) && stem.length > suffix.length) {
        stem = stem.slice(0, stem.length - suffix.length);
        changed = true;
        break;
      }
    }
  }
  return stem;
}

async function inspectFileFast(file: File): Promise<QuickJpegInfo | null> {
  try {
    if (isExternalHdrName(file.name)) {
      const full = new Uint8Array(await file.arrayBuffer());
      if (!detectExternalHdrContainer(full)) return null;
      const probed = await probeExternalHdr(full);
      return {
        width: probed.width,
        height: probed.height,
        fileSize: file.size,
        subsampling: `${probed.bitDepth}-bit`,
        gamut: probed.gamut,
        hasGainMap: false,
        isHdr: probed.isHdr,
        hdrContainer: probed.container,
        hdrTransfer: probed.transfer,
        bitDepth: probed.bitDepth,
        nominalPeakNits: probed.nominalPeakNits,
        originalDocumentId: probed.originalDocumentId,
      };
    }

    const sliceEnd = Math.min(file.size, HEADER_PREFIX_BYTES);
    const prefix = new Uint8Array(await file.slice(0, sliceEnd).arrayBuffer());
    const quick = inspectJpegHeaderQuick(prefix, file.size);
    if (quick) return quick;
    if (sliceEnd < file.size) {
      const full = new Uint8Array(await file.arrayBuffer());
      return inspectJpegHeaderQuick(full, file.size);
    }
    return null;
  } catch {
    return null;
  }
}

async function mapWithConcurrency<T, R>(
  items: T[],
  limit: number,
  worker: (item: T, index: number) => Promise<R>,
): Promise<R[]> {
  const results = new Array<R>(items.length);
  let nextIdx = 0;

  async function runWorker() {
    while (nextIdx < items.length) {
      const idx = nextIdx++;
      results[idx] = await worker(items[idx], idx);
    }
  }

  const count = Math.min(limit, items.length);
  await Promise.all(Array.from({ length: count }, () => runWorker()));
  return results;
}

function isHdrEntry(entry: BatchImageEntry): boolean {
  return Boolean(entry.info.isHdr ?? entry.info.hasGainMap);
}

function isSdrJpegEntry(entry: BatchImageEntry): boolean {
  return !isHdrEntry(entry) && !entry.info.hdrContainer;
}

function pairEntries(
  valid: BatchImageEntry[],
  existingOutputNames: Set<string>,
): {
  pairs: BatchPair[];
  skippedExistingCount: number;
  unpairedCount: number;
} {
  const used = new Array<boolean>(valid.length).fill(false);
  const pairs: BatchPair[] = [];

  // Pass 1: exact XMP OriginalDocumentID match
  const byDocId = new Map<string, number[]>();
  for (let i = 0; i < valid.length; i++) {
    const docId = valid[i].info.originalDocumentId;
    if (docId) {
      const list = byDocId.get(docId);
      if (list) list.push(i);
      else byDocId.set(docId, [i]);
    }
  }

  for (const indices of byDocId.values()) {
    const sdrs = indices.filter((i) => isSdrJpegEntry(valid[i]));
    const hdrs = indices.filter((i) => isHdrEntry(valid[i]));
    if (sdrs.length === 1 && hdrs.length === 1) {
      const si = sdrs[0];
      const hi = hdrs[0];
      if (
        valid[si].info.width === valid[hi].info.width &&
        valid[si].info.height === valid[hi].info.height
      ) {
        used[si] = true;
        used[hi] = true;
        const outputName = computeOutputFileName(valid[si].name);
        pairs.push({
          id: `${valid[si].name}::${valid[hi].name}`,
          sdr: valid[si],
          hdr: valid[hi],
          outputName,
          alreadyExported: existingOutputNames.has(outputName.toLowerCase()),
          matchedByDocId: true,
        });
      }
    }
  }

  // Pass 2: fallback normalized stem match for remaining files
  const byStem = new Map<string, number[]>();
  for (let i = 0; i < valid.length; i++) {
    if (used[i]) continue;
    const key = normalizeStemFallback(valid[i].name);
    const list = byStem.get(key);
    if (list) list.push(i);
    else byStem.set(key, [i]);
  }

  for (const indices of byStem.values()) {
    const sdrs = indices.filter((i) => !used[i] && isSdrJpegEntry(valid[i]));
    const hdrs = indices.filter((i) => !used[i] && isHdrEntry(valid[i]));
    if (sdrs.length === 1 && hdrs.length === 1) {
      const si = sdrs[0];
      const hi = hdrs[0];
      if (
        valid[si].info.width === valid[hi].info.width &&
        valid[si].info.height === valid[hi].info.height
      ) {
        used[si] = true;
        used[hi] = true;
        const outputName = computeOutputFileName(valid[si].name);
        pairs.push({
          id: `${valid[si].name}::${valid[hi].name}`,
          sdr: valid[si],
          hdr: valid[hi],
          outputName,
          alreadyExported: existingOutputNames.has(outputName.toLowerCase()),
          matchedByDocId: false,
        });
      }
    }
  }

  pairs.sort((a, b) => a.sdr.name.localeCompare(b.sdr.name));
  const skippedExistingCount = pairs.filter((p) => p.alreadyExported).length;
  const unpairedCount = used.filter((u) => !u).length;
  return { pairs, skippedExistingCount, unpairedCount };
}

export async function collectExistingFileNames(
  dirHandle: FsDirectoryHandle,
): Promise<Set<string>> {
  const names = new Set<string>();
  for await (const entry of dirHandle.values()) {
    if (entry.kind === "file") {
      names.add(entry.name.toLowerCase());
    }
  }
  return names;
}

export async function scanDirectoryHandle(
  dirHandle: FsDirectoryHandle,
  outputDirHandle: FsDirectoryHandle | null,
  onProgress?: (scanned: number, total: number) => void,
): Promise<BatchScanReport> {
  const candidateHandles: FsFileHandle[] = [];
  const sameDirExisting = new Set<string>();
  let ignoredOutputsCount = 0;

  for await (const entry of dirHandle.values()) {
    if (entry.kind !== "file") continue;
    sameDirExisting.add(entry.name.toLowerCase());
    if (!isSupportedBatchImageName(entry.name)) continue;
    if (isExportedOutputName(entry.name)) {
      ignoredOutputsCount++;
    } else {
      candidateHandles.push(entry);
    }
  }

  const existingOutputNames = outputDirHandle
    ? await collectExistingFileNames(outputDirHandle)
    : sameDirExisting;

  let scanned = 0;
  const total = candidateHandles.length;
  onProgress?.(0, total);

  const inspected = await mapWithConcurrency(
    candidateHandles,
    SCAN_CONCURRENCY,
    async (handle) => {
      try {
        const file = await handle.getFile();
        const info = await inspectFileFast(file);
        scanned++;
        onProgress?.(scanned, total);
        if (!info) return null;
        return {
          name: handle.name,
          handle,
          info,
        } as BatchImageEntry;
      } catch {
        scanned++;
        onProgress?.(scanned, total);
        return null;
      }
    },
  );

  const valid = inspected.filter((x): x is BatchImageEntry => x !== null);
  const invalidCount = inspected.length - valid.length;
  const { pairs, skippedExistingCount, unpairedCount } = pairEntries(
    valid,
    existingOutputNames,
  );

  return {
    folderName: dirHandle.name,
    sourceMode: "fsaa",
    dirHandle,
    pairs,
    ignoredOutputsCount,
    skippedExistingCount,
    unpairedCount,
    invalidCount,
  };
}

export async function scanFallbackFileList(
  fileList: FileList | File[],
  onProgress?: (scanned: number, total: number) => void,
): Promise<BatchScanReport> {
  const allFiles = Array.from(fileList);
  // Keep top-level files (or all if flat selection) and derive folder name from webkitRelativePath
  let folderName = "Selected Folder";
  const topLevelFiles: File[] = [];
  for (const f of allFiles) {
    const rel = (f as File & { webkitRelativePath?: string })
      .webkitRelativePath;
    if (rel && rel.includes("/")) {
      const parts = rel.split("/");
      folderName = parts[0] || folderName;
      if (parts.length > 2) continue; // 1-level directory scan matching desktop & FSAA
    }
    topLevelFiles.push(f);
  }

  const candidates: File[] = [];
  const existingNames = new Set<string>();
  let ignoredOutputsCount = 0;

  for (const file of topLevelFiles) {
    existingNames.add(file.name.toLowerCase());
    if (!isSupportedBatchImageName(file.name)) continue;
    if (isExportedOutputName(file.name)) {
      ignoredOutputsCount++;
    } else {
      candidates.push(file);
    }
  }

  let scanned = 0;
  const total = candidates.length;
  onProgress?.(0, total);

  const inspected = await mapWithConcurrency(
    candidates,
    SCAN_CONCURRENCY,
    async (file) => {
      const info = await inspectFileFast(file);
      scanned++;
      onProgress?.(scanned, total);
      if (!info) return null;
      return {
        name: file.name,
        file,
        info,
      } as BatchImageEntry;
    },
  );

  const valid = inspected.filter((x): x is BatchImageEntry => x !== null);
  const invalidCount = inspected.length - valid.length;
  const { pairs, skippedExistingCount, unpairedCount } = pairEntries(
    valid,
    existingNames,
  );

  return {
    folderName,
    sourceMode: "fallback",
    dirHandle: null,
    pairs,
    ignoredOutputsCount,
    skippedExistingCount,
    unpairedCount,
    invalidCount,
  };
}

export async function readEntryBytes(
  entry: BatchImageEntry,
): Promise<ArrayBuffer> {
  if (entry.handle) {
    const file = await entry.handle.getFile();
    return file.arrayBuffer();
  }
  if (entry.file) {
    return entry.file.arrayBuffer();
  }
  throw new Error(`Missing file source for ${entry.name}`);
}

export async function ensureReadWritePermission(
  dirHandle: FsDirectoryHandle,
): Promise<boolean> {
  if (typeof dirHandle.queryPermission === "function") {
    const perm = await dirHandle.queryPermission({ mode: "readwrite" });
    if (perm === "granted") return true;
  }
  if (typeof dirHandle.requestPermission === "function") {
    const perm = await dirHandle.requestPermission({ mode: "readwrite" });
    return perm === "granted";
  }
  return true;
}

export async function writeOutputToDirectory(
  dirHandle: FsDirectoryHandle,
  fileName: string,
  bytes: Uint8Array,
): Promise<void> {
  const granted = await ensureReadWritePermission(dirHandle);
  if (!granted) {
    throw new Error("Write permission denied for target directory");
  }
  const fileHandle = await dirHandle.getFileHandle(fileName, { create: true });
  const writable = await fileHandle.createWritable();
  try {
    await writable.write(bytes as unknown as BufferSource);
  } finally {
    await writable.close();
  }
}

export function triggerBrowserDownload(
  fileName: string,
  bytes: Uint8Array,
): void {
  const blob = new Blob([bytes as BlobPart], { type: "image/jpeg" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = fileName;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}

function openHandleDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(IDB_NAME, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(IDB_STORE)) {
          db.createObjectStore(IDB_STORE);
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

export async function saveLastDirHandle(
  handle: FsDirectoryHandle,
): Promise<void> {
  const db = await openHandleDb();
  if (!db) return;
  try {
    await new Promise<void>((resolve) => {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).put(handle, IDB_LAST_DIR_KEY);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    });
  } finally {
    db.close();
  }
}

export async function loadLastDirHandle(): Promise<FsDirectoryHandle | null> {
  const db = await openHandleDb();
  if (!db) return null;
  try {
    return await new Promise<FsDirectoryHandle | null>((resolve) => {
      const tx = db.transaction(IDB_STORE, "readonly");
      const req = tx.objectStore(IDB_STORE).get(IDB_LAST_DIR_KEY);
      req.onsuccess = () =>
        resolve((req.result as FsDirectoryHandle | undefined) ?? null);
      req.onerror = () => resolve(null);
    });
  } finally {
    db.close();
  }
}
