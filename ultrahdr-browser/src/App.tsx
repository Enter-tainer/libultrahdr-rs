import React from "react";
import { Upload, Wand2, Film } from "lucide-react";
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
import { Textarea } from "./components/ui/textarea";
import { Select } from "./components/ui/select";
import {
  useI18n,
  supportedLanguages,
  statusKeyFromMessage,
  type Lang,
  type TranslationKey,
} from "./lib/i18n";
import type { EngineKind, WorkerStatus } from "./types/worker";

type Mode = "bake" | "motion";
type StatusEntry = {
  key?: TranslationKey;
  text?: string;
  params?: Record<string, string | number>;
};

const worker = new Worker(new URL("./worker.ts", import.meta.url), {
  type: "module",
});

function appendSuffix(filename: string, suffix: string, fallbackExt: string) {
  const lastDot = filename.lastIndexOf(".");
  if (lastDot > 0 && lastDot < filename.length - 1) {
    const base = filename.slice(0, lastDot);
    const ext = filename.slice(lastDot);
    return `${base}${suffix}${ext}`;
  }
  return `${filename}${suffix}.${fallbackExt}`;
}

function defaultBakeOutName(files: File[]) {
  const two = files.slice(0, 2);
  const sdrNamed = two.find((f) => /sdr/i.test(f.name));
  if (sdrNamed) return appendSuffix(sdrNamed.name, "-merge", "jpg");
  if (two.length === 2) {
    if (/hdr/i.test(two[0].name) && !/hdr/i.test(two[1].name)) {
      return appendSuffix(two[1].name, "-merge", "jpg");
    }
    if (/hdr/i.test(two[1].name) && !/hdr/i.test(two[0].name)) {
      return appendSuffix(two[0].name, "-merge", "jpg");
    }
  }
  if (two[0]?.name) {
    return appendSuffix(two[0].name, "-merge", "jpg");
  }
  return "ultrahdr_bake_out.jpg";
}

type MediaKind = "jpeg" | "video" | "unknown";

function detectMediaKind(file: File): MediaKind {
  const ext = file.name.split(".").pop()?.toLowerCase();
  if (file.type === "image/jpeg" || ext === "jpg" || ext === "jpeg") {
    return "jpeg";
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

function defaultMotionOutName(files: File[]) {
  const two = files.slice(0, 2);
  const photo =
    two.find((f) => detectMediaKind(f) === "jpeg") ||
    (two.length > 0 ? two[0] : null);
  if (photo?.name) {
    return appendSuffix(photo.name, "-motion", "jpg");
  }
  return "motionphoto.jpg";
}

export default function App() {
  const { t, translateStatus, lang, setLang } = useI18n();
  const [mode, setMode] = React.useState<Mode>("bake");
  const [engine, setEngine] = React.useState<EngineKind>("native");
  const [status, setStatus] = React.useState<StatusEntry>({
    key: "statusIdle",
  });
  const [log, setLog] = React.useState<string[]>([]);
  const [outputUrl, setOutputUrl] = React.useState<string | null>(null);
  const [outputName, setOutputName] = React.useState<string | null>(null);
  const [bakeOutName, setBakeOutName] = React.useState<string>("");
  const [motionOutName, setMotionOutName] = React.useState<string>("");
  const [bakePreviews, setBakePreviews] = React.useState<{
    a?: string;
    b?: string;
  }>({});
  const [motionPreviews, setMotionPreviews] = React.useState<{
    a?: string;
    b?: string;
  }>({});

  const [bakeInputs, setBakeInputs] = React.useState({
    gainmapQ: 90,
    scale: 2,
    multichannel: true,
    targetPeak: "",
  });
  const [bakeFiles, setBakeFiles] = React.useState<File[]>([]);
  const [motionInputs, setMotionInputs] = React.useState({
    timestampUs: "",
  });
  const [motionFiles, setMotionFiles] = React.useState<File[]>([]);
  const bakeDefaultOut = React.useMemo(
    () => defaultBakeOutName(bakeFiles),
    [bakeFiles],
  );
  const motionDefaultOut = React.useMemo(
    () => defaultMotionOutName(motionFiles),
    [motionFiles],
  );
  const resolvedStatus = React.useMemo(
    () => (status.key ? t(status.key, status.params) : status.text || ""),
    [status, t],
  );

  const renderMotionPreview = (slot: 0 | 1) => {
    const url = slot === 0 ? motionPreviews.a : motionPreviews.b;
    if (!url) return null;
    const file = motionFiles[slot];
    const kind = file ? detectMediaKind(file) : "unknown";
    const commonClass = "w-full rounded-lg border border-slate-800";
    if (kind === "video") {
      return (
        <video
          src={url}
          className={commonClass}
          controls
          playsInline
          muted
          loop
        />
      );
    }
    return <img src={url} alt={t("previewA")} className={commonClass} />;
  };

  React.useEffect(() => {
    worker.onmessage = (event: MessageEvent<WorkerStatus>) => {
      const { type, payload } = event.data;
      if (type === "status") {
        const key = statusKeyFromMessage(payload);
        if (key) {
          const msg = t(key);
          setStatus({ key });
          setLog((prev) => [...prev, msg]);
        } else {
          const translated = translateStatus(payload);
          setStatus({ text: translated });
          setLog((prev) => [...prev, translated]);
        }
      } else if (type === "stdout") {
        setLog((prev) => [...prev, payload]);
      } else if (type === "stderr") {
        setLog((prev) => [...prev, `${t("logErrorPrefix")} ${payload}`]);
      } else if (type === "done") {
        const blob = new Blob([payload.buffer], { type: "image/jpeg" });
        const url = URL.createObjectURL(blob);
        setOutputUrl((prev) => {
          if (prev) URL.revokeObjectURL(prev);
          return url;
        });
        setOutputName(payload.fileName);
        setStatus({ key: "statusDone" });
        setLog((prev) => [...prev, t("wroteFile", { file: payload.fileName })]);
      } else if (type === "error") {
        setStatus({ key: "statusError" });
        setLog((prev) => [...prev, `${t("logErrorPrefix")} ${payload}`]);
      }
    };
  }, [t, translateStatus]);

  const handleBakeFiles = (list: FileList | null) => {
    const files = Array.from(list || []).slice(0, 2);
    setBakeFiles(files);
    setBakePreviews((p) => {
      if (p.a) URL.revokeObjectURL(p.a);
      if (p.b) URL.revokeObjectURL(p.b);
      return {
        a: files[0] ? URL.createObjectURL(files[0]) : undefined,
        b: files[1] ? URL.createObjectURL(files[1]) : undefined,
      };
    });
  };

  const handleMotionFiles = (list: FileList | null) => {
    const files = Array.from(list || []).slice(0, 2);
    setMotionFiles(files);
    setMotionPreviews((p) => {
      if (p.a) URL.revokeObjectURL(p.a);
      if (p.b) URL.revokeObjectURL(p.b);
      return {
        a: files[0] ? URL.createObjectURL(files[0]) : undefined,
        b: files[1] ? URL.createObjectURL(files[1]) : undefined,
      };
    });
  };

  const handleBake = async () => {
    if (bakeFiles.length !== 2) {
      setStatus({ key: "statusNeedTwoJpegs" });
      setLog((prev) => [...prev, t("statusNeedTwoJpegs")]);
      return;
    }
    setOutputUrl((prev) => {
      if (prev) URL.revokeObjectURL(prev);
      return null;
    });
    setLog([]);
    setStatus({ key: "statusPreparing" });
    const selected = bakeFiles.slice(0, 2);
    const buffers = await Promise.all(selected.map((f) => f.arrayBuffer()));
    const files = selected.map((f, idx) => ({
      name: f.name || `input${idx + 1}.jpg`,
      buffer: buffers[idx],
    }));
    const outName = (bakeOutName || "").trim() || bakeDefaultOut;
    worker.postMessage(
      {
        type: "bake",
        files,
        opts: {
          outName,
          gainmapQ: bakeInputs.gainmapQ,
          scale: bakeInputs.scale,
          multichannel: bakeInputs.multichannel,
          targetPeak: bakeInputs.targetPeak
            ? Number(bakeInputs.targetPeak)
            : undefined,
          engine,
        },
      },
      files.map((f) => f.buffer),
    );
  };

  const handleMotion = async () => {
    if (motionFiles.length !== 2) {
      setStatus({ key: "statusNeedPhotoVideo" });
      setLog((prev) => [...prev, t("statusNeedPhotoVideo")]);
      return;
    }
    setOutputUrl((prev) => {
      if (prev) URL.revokeObjectURL(prev);
      return null;
    });
    setLog([]);
    setStatus({ key: "statusPreparing" });
    const selected = motionFiles.slice(0, 2);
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

  return (
    <div className="mx-auto flex min-h-screen max-w-6xl flex-col gap-6 px-6 py-10">
      <header className="flex flex-col gap-4 md:flex-row md:items-center md:justify-between">
        <div>
          <p className="text-sm uppercase tracking-[0.3em] text-slate-400">
            UltraHDR
          </p>
          <h1 className="text-3xl font-semibold text-white">
            {t("headerTitle")}
          </h1>
          <p className="text-slate-400">{t("headerSubtitle")}</p>
        </div>
        <div className="flex flex-col gap-2 md:items-end">
          <a
            href="https://github.com/Enter-tainer/libultrahdr-rs"
            target="_blank"
            rel="noreferrer"
            className="inline-flex w-fit items-center gap-2 rounded-lg border border-slate-800 bg-slate-900/70 px-3 py-2 text-sm text-slate-100 hover:border-slate-700 hover:bg-slate-800"
            title="Open repository in GitHub"
          >
            <svg
              xmlns="http://www.w3.org/2000/svg"
              viewBox="0 0 24 24"
              fill="currentColor"
              className="h-4 w-4"
              aria-hidden
            >
              <path d="M12 .5a12 12 0 0 0-3.79 23.4c.6.11.82-.26.82-.58v-2.1c-3.34.73-4.04-1.61-4.04-1.61-.55-1.4-1.35-1.77-1.35-1.77-1.1-.76.08-.74.08-.74 1.22.09 1.86 1.25 1.86 1.25 1.08 1.85 2.83 1.32 3.52 1 .11-.78.42-1.32.76-1.62-2.66-.31-5.46-1.33-5.46-5.9 0-1.3.47-2.36 1.24-3.19-.12-.31-.54-1.55.12-3.22 0 0 1-.32 3.3 1.22a11.5 11.5 0 0 1 6 0c2.3-1.54 3.29-1.22 3.29-1.22.66 1.67.24 2.9.12 3.22.78.83 1.23 1.9 1.23 3.2 0 4.59-2.8 5.58-5.47 5.88.43.36.81 1.08.81 2.17v3.22c0 .32.21.7.82.58A12 12 0 0 0 12 .5Z" />
            </svg>
            {t("repoLink")}
          </a>
          <div className="flex flex-wrap items-center gap-3">
            <div className="flex items-center gap-2">
              <Label className="text-slate-300" title={t("tooltipEngine")}>
                {t("engineLabel")}
              </Label>
              <Select
                aria-label={t("engineLabel")}
                value={engine}
                onChange={(e) => setEngine(e.target.value as EngineKind)}
                className="w-44"
              >
                <option value="native">{t("engineNative")}</option>
                <option value="wasi">{t("engineWasi")}</option>
              </Select>
            </div>
            <div className="flex items-center gap-2">
              <Label className="text-slate-300">{t("languageLabel")}</Label>
              <Select
                aria-label={t("languageLabel")}
                value={lang}
                onChange={(e) => setLang(e.target.value as Lang)}
                className="w-40"
              >
                {supportedLanguages.map((item) => (
                  <option key={item.value} value={item.value}>
                    {item.label}
                  </option>
                ))}
              </Select>
            </div>
          </div>
          <div className="rounded-xl border border-slate-800 bg-slate-900/50 px-4 py-3 text-sm text-slate-300">
            <p>
              {t("statusLabel")}: {resolvedStatus}
            </p>
            <p className="text-xs text-slate-500">
              {engine === "native"
                ? t("statusUsesNative")
                : t("statusUsesShim")}
            </p>
          </div>
        </div>
      </header>

      <Tabs defaultValue="bake" className="w-full">
        <TabsList className="bg-slate-900">
          <TabsTrigger value="bake" onClick={() => setMode("bake")}>
            <Wand2 className="mr-2 h-4 w-4" />
            {t("tabBake")}
          </TabsTrigger>
          <TabsTrigger value="motion" onClick={() => setMode("motion")}>
            <Film className="mr-2 h-4 w-4" />
            {t("tabMotion")}
          </TabsTrigger>
        </TabsList>

        <TabsContent value="bake">
          <Card>
            <CardHeader>
              <CardTitle>{t("bakeTitle")}</CardTitle>
              <CardDescription>{t("bakeDescription")}</CardDescription>
            </CardHeader>
            <CardContent className="grid gap-4 md:grid-cols-2">
              <div className="space-y-3">
                <Label
                  className="flex items-center gap-2"
                  title={t("tooltipInputPair")}
                >
                  <Upload className="h-4 w-4" /> {t("inputPair")}
                </Label>
                <Input
                  type="file"
                  accept="image/jpeg"
                  multiple
                  onChange={(e) => handleBakeFiles(e.target.files)}
                />
                <div className="grid grid-cols-2 gap-2">
                  {bakePreviews.a && (
                    <img
                      src={bakePreviews.a}
                      alt={t("previewA")}
                      className="w-full rounded-lg border border-slate-800"
                    />
                  )}
                  {bakePreviews.b && (
                    <img
                      src={bakePreviews.b}
                      alt={t("previewB")}
                      className="w-full rounded-lg border border-slate-800"
                    />
                  )}
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <div>
                    <Label title={t("tooltipGainmapQuality")}>
                      {t("gainmapQuality")}
                    </Label>
                    <Input
                      type="number"
                      min={1}
                      max={100}
                      value={bakeInputs.gainmapQ}
                      onChange={(e) =>
                        setBakeInputs((s) => ({
                          ...s,
                          gainmapQ: Number(e.target.value || 90),
                        }))
                      }
                    />
                  </div>
                  <div>
                    <Label title={t("tooltipScale")}>{t("scale")}</Label>
                    <Input
                      type="number"
                      min={1}
                      step={1}
                      value={bakeInputs.scale}
                      onChange={(e) =>
                        setBakeInputs((s) => ({
                          ...s,
                          scale: Number(e.target.value || 2),
                        }))
                      }
                    />
                  </div>
                  <div>
                    <Label title={t("tooltipTargetPeak")}>
                      {t("targetPeak")}
                    </Label>
                    <Input
                      type="number"
                      placeholder={t("targetPeakPlaceholder")}
                      value={bakeInputs.targetPeak}
                      onChange={(e) =>
                        setBakeInputs((s) => ({
                          ...s,
                          targetPeak: e.target.value,
                        }))
                      }
                    />
                  </div>
                  <div className="flex items-end gap-2">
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
                      className="h-4 w-4 rounded border-slate-600 bg-slate-900"
                    />
                    <Label htmlFor="mc" title={t("tooltipMultichannel")}>
                      {t("multichannel")}
                    </Label>
                  </div>
                </div>
              </div>

              <div className="flex flex-col gap-3">
                <div>
                  <Label title={t("outputName")}>{t("outputName")}</Label>
                  <Input
                    value={bakeOutName}
                    placeholder={bakeDefaultOut}
                    onChange={(e) => setBakeOutName(e.target.value)}
                  />
                </div>
                <Button onClick={handleBake} className="w-full">
                  {t("runBake")}
                </Button>
                <Textarea
                  readOnly
                  value={log.join("\n")}
                  className="h-40 text-xs font-mono"
                  placeholder={t("logsPlaceholder")}
                />
                {outputUrl && (
                  <div className="space-y-2 rounded-lg border border-slate-800 bg-slate-900/50 p-3">
                    <div className="flex items-center justify-between">
                      <p className="text-sm text-slate-300">
                        {outputName || bakeDefaultOut}
                      </p>
                      <a
                        href={outputUrl}
                        download={outputName || bakeDefaultOut}
                        className="text-primary underline"
                      >
                        {t("download")}
                      </a>
                    </div>
                    <img
                      src={outputUrl}
                      alt={t("outputAlt")}
                      className="w-full rounded-lg border border-slate-800"
                    />
                  </div>
                )}
              </div>
            </CardContent>
          </Card>
        </TabsContent>

        <TabsContent value="motion">
          <Card>
            <CardHeader>
              <CardTitle>{t("motionTitle")}</CardTitle>
              <CardDescription>{t("motionDescription")}</CardDescription>
            </CardHeader>
            <CardContent className="grid gap-4 md:grid-cols-2">
              <div className="space-y-3">
                <Label
                  className="flex items-center gap-2"
                  title={t("tooltipMotionPair")}
                >
                  <Upload className="h-4 w-4" /> {t("motionPair")}
                </Label>
                <Input
                  type="file"
                  accept="image/jpeg,video/mp4,video/quicktime,video/*"
                  multiple
                  onChange={(e) => handleMotionFiles(e.target.files)}
                />
                <div className="grid grid-cols-2 gap-2">
                  {renderMotionPreview(0)}
                  {renderMotionPreview(1)}
                </div>
                <div>
                  <Label title={t("tooltipTimestamp")}>{t("timestamp")}</Label>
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
                  />
                </div>
              </div>

              <div className="flex flex-col gap-3">
                <div>
                  <Label title={t("outputName")}>{t("outputName")}</Label>
                  <Input
                    value={motionOutName}
                    placeholder={motionDefaultOut}
                    onChange={(e) => setMotionOutName(e.target.value)}
                  />
                </div>
                <Button onClick={handleMotion} className="w-full">
                  {t("buildMotion")}
                </Button>
                <Textarea
                  readOnly
                  value={log.join("\n")}
                  className="h-40 text-xs font-mono"
                  placeholder={t("logsPlaceholder")}
                />
                {outputUrl && (
                  <div className="space-y-2 rounded-lg border border-slate-800 bg-slate-900/50 p-3">
                    <div className="flex items-center justify-between">
                      <p className="text-sm text-slate-300">
                        {outputName || motionDefaultOut}
                      </p>
                      <a
                        href={outputUrl}
                        download={outputName || motionDefaultOut}
                        className="text-primary underline"
                      >
                        {t("download")}
                      </a>
                    </div>
                    <img
                      src={outputUrl}
                      alt={t("motionAlt")}
                      className="w-full rounded-lg border border-slate-800"
                    />
                  </div>
                )}
              </div>
            </CardContent>
          </Card>
        </TabsContent>
      </Tabs>
    </div>
  );
}
