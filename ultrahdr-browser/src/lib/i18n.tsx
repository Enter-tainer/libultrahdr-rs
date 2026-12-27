import React from "react";

export type Lang = "en" | "zh-CN" | "zh-TW" | "ja" | "ko";

type TranslationDict = Record<Lang, Record<string, string>>;

const translations: TranslationDict = {
  en: {
    headerTitle: "UltraHDR Studio",
    headerSubtitle:
      "Bake UltraHDR JPEGs and Motion Photos locally in your browser — SDR base is preserved losslessly.",
    repoLink: "Repository",
    statusLabel: "Status",
    statusUsesShim: "WASI (libultrahdr)",
    statusUsesNative: "Native GPU (WebGL2)",
    engineLabel: "Engine",
    engineNative: "Native GPU (Fast)",
    engineWasi: "WASI (libultrahdr)",
    tooltipEngine:
      "Native GPU uses browser JPEG decode + WebGL2 shaders (fastest for 30-60MP); WASI runs libultrahdr directly.",
    tabBake: "UltraHDR Bake",
    tabBatch: "Folder Batch",
    tabMotion: "Motion Photo",
    bakeTitle: "HDR + SDR ➜ UltraHDR",
    bakeDescription:
      "Drop an HDR image (GainMap JPEG, 16-bit PQ/HLG/Linear PNG, or JPEG XL) and an SDR JPEG. Ordering is auto-detected and the SDR base bitstream is reused losslessly.",
    dropBakeHint: "Drop HDR + SDR files here, or click to browse",
    dropBakeSub:
      "Supports GainMap JPEG, 16-bit PNG (PQ/HLG), or JXL + SDR JPEG",
    dropMotionHint:
      "Drop a JPEG photo and an MP4/MOV video, or click to browse",
    dropMotionSub: "Supports both plain JPEGs and UltraHDR JPEGs",
    clearAll: "Clear",
    removeFile: "Remove",
    roleHdr: "HDR GainMap",
    roleSdr: "SDR Base",
    rolePhotoUhdr: "UltraHDR Photo",
    rolePhoto: "JPEG Photo",
    roleVideo: "Video Clip",
    warnBothHdr:
      "Both files are HDR inputs. Please provide one HDR file (GainMap JPEG / PNG / JXL) and one plain SDR JPEG.",
    warnNeitherHdr:
      "Neither file is recognized as HDR (ISO 21496-1 / XMP GainMap JPEG, or PQ/HLG/Linear PNG / JXL).",
    warnNeedSdrJpeg:
      "The SDR base image must be a plain JPEG so its bitstream can be preserved losslessly.",
    warnResMismatch:
      "Resolution mismatch: {a} vs {b}. Both images must have identical dimensions.",
    warnNeedPhotoAndVideo:
      "Please provide one JPEG photo and one MP4/MOV video.",
    presetsLabel: "Presets",
    presetBalanced: "Balanced",
    presetHigh: "High Fidelity",
    presetCompact: "Compact",
    gainmapQuality: "GainMap quality",
    warnHighQ:
      "Q97–100 greatly increases GainMap size with negligible visual gain.",
    scale: "GainMap resolution",
    scaleFull: "1× Full",
    scaleHalf: "2× Half",
    scaleQuarter: "4× Quarter",
    targetPeak: "Target peak (nits)",
    targetPeakPlaceholder: "auto",
    targetPeakAutoWithVal: "auto ({nits} nits)",
    multichannel: "Multi-channel RGB GainMap",
    tooltipGainmapQuality: "JPEG quality (50-100) for the embedded gain map.",
    tooltipScale:
      "Gain map downscale factor. 2× (half width/height) is standard and 4× smaller than 1×.",
    tooltipTargetPeak:
      "Optional target peak brightness in nits. Leave blank to inherit from HDR input.",
    tooltipMultichannel:
      "Encode separate RGB gain channels (better when HDR and SDR have different color grading) vs single-channel luma.",
    estOutput: "Est. output",
    runBake: "Bake UltraHDR",
    running: "Processing…",
    outputName: "Output filename",
    download: "Download",
    sendToMotion: "Send to Motion Photo",
    previewOutput: "UltraHDR Output",
    previewGainMap: "GainMap",
    outputEmptyTitle: "Output preview & size breakdown",
    outputEmptyDesc:
      "Select an HDR + SDR pair and click Bake to inspect exact output size, GainMap overhead, and preview.",
    motionEmptyTitle: "Motion Photo output",
    motionEmptyDesc:
      "Select a photo (plain or UltraHDR JPEG) and a short MP4/MOV clip to assemble a Motion Photo.",
    metricTotal: "Output size",
    metricTime: "Elapsed",
    metricBase: "SDR Base (lossless)",
    metricGainMap: "GainMap",
    metricVideo: "Embedded Video",
    metricPeak: "Peak",
    deltaVsSdr: "{delta} vs SDR",
    logsToggle: "Diagnostic logs",
    logsPlaceholder: "Logs will appear here…",
    outputAlt: "UltraHDR output",
    motionTitle: "Motion Photo (JPEG + MP4)",
    motionDescription:
      "Embed a short MP4/MOV clip into a plain JPEG or UltraHDR JPEG container (preserving GainMap & MPF).",
    timestamp: "Timestamp (µs)",
    timestampPlaceholder: "0",
    tooltipTimestamp:
      "Optional microsecond offset where motion should start (default 0).",
    buildMotion: "Build Motion Photo",
    motionAlt: "Motion Photo",
    languageLabel: "Language",
    statusIdle: "Idle",
    statusPreparing: "Preparing…",
    statusNeedTwoJpegs: "Please choose one HDR and one SDR JPEG file",
    statusNeedPhotoVideo: "Please choose both photo and video",
    statusDone: "Done",
    statusError: "Error",
    statusPreparingFs: "Preparing WASI FS…",
    statusFetchingWasm: "Fetching wasm…",
    statusRunning: "Running ultrahdr-bake…",
    statusRunningNative: "Running native GPU pipeline…",
    statusOutputMissing: "Output file missing",
    wroteFile: "Wrote {file}",
    logErrorPrefix: "[err]",
    batchTitle: "Local Folder Batch Bake",
    batchDescription:
      "Select or drop a Lightroom export folder to auto-pair HDR + SDR, skip already exported files, and write directly back to disk.",
    batchSelectFolder: "Open Folder",
    batchOutSameAsSdr: "Out: Same as SDR",
    batchOutPrefix: "Out",
    batchResetOutDir: "Reset to same folder as SDR",
    batchRescan: "Rescan",
    batchStart: "Bake Selected ({count})",
    batchStop: "Stop",
    batchWriteDirect: "Direct Disk Write",
    batchWriteDownload: "Download Mode",
    batchFsaaNotice:
      "This browser does not support File System Access API. Outputs will download automatically; use Chrome or Edge for direct folder write-back.",
    batchPermDenied: "Write permission was denied for the selected folder.",
    batchSkipExisting: "Skip already exported",
    batchSkipExistingDesc:
      "Automatically skips pairs whose *-merge.jpg already exists (you can still check individual rows to overwrite).",
    batchStatPairs: "Pairs",
    batchStatPending: "Pending",
    batchStatSkipped: "Existing",
    batchStatIgnored: "Ignored outputs",
    batchDropHint: "Drop an export folder here, or click Open Folder",
    batchDropSub:
      "Auto-pairs SDR JPEG with HDR JPEG / 16-bit PNG / JXL via XMP OriginalDocumentID (with stem fallback) and ignores existing *-merge.jpg / *-motion.jpg files.",
    batchReopenLast: "Reopen “{name}”",
    batchScanning: "Scanning folder headers…",
    batchSelectPending: "Select Pending",
    batchSelectAll: "All",
    batchSelectNone: "None",
    batchSelectedSummary: "{selected} / {total} selected",
    batchUnpairedCount: "{count} unpaired",
    batchProcessingItem: "Baking: {name}",
    batchFinished: "Batch complete",
    batchNoPairsTitle: "No HDR + SDR pairs found",
    batchNoPairsDesc:
      "Make sure the folder contains matching SDR JPEGs and HDR files (GainMap JPEG, 16-bit PQ/HLG PNG, or JXL) with identical resolutions.",
    batchMatchStem: "Stem",
    batchStatusReady: "Ready",
    batchStatusSkipped: "Skipped",
    batchStatusOverwrite: "Overwrite",
    batchStatusQueued: "Queued",
    batchStatusBaking: "Baking…",
    batchStatusDone: "Done",
    batchStatusFailed: "Failed",
  },
  "zh-CN": {
    headerTitle: "UltraHDR Studio",
    headerSubtitle:
      "在浏览器本地合成 UltraHDR 与动态照片——原 SDR 本体无损复用，不重压缩。",
    repoLink: "项目主页",
    statusLabel: "状态",
    statusUsesShim: "WASI（libultrahdr）",
    statusUsesNative: "原生 GPU（WebGL2）",
    engineLabel: "引擎",
    engineNative: "原生 GPU（极速）",
    engineWasi: "WASI（libultrahdr）",
    tooltipEngine:
      "原生 GPU 使用浏览器原生 JPEG 解码与 WebGL2 着色器（适合 30-60MP 大图）；WASI 直接运行 libultrahdr。",
    tabBake: "UltraHDR 合成",
    tabBatch: "批量文件夹",
    tabMotion: "动态照片",
    bakeTitle: "HDR + SDR ➜ UltraHDR",
    bakeDescription:
      "拖入一张 HDR 图像（增益图 JPEG、16 位 PQ/HLG/Linear PNG 或 JPEG XL）和一张 SDR JPEG，自动识别顺序，原 SDR 码流无损透传。",
    dropBakeHint: "拖入 HDR 与 SDR 图像，或点击选择文件",
    dropBakeSub: "支持增益图 JPEG / 16 位 PNG（PQ/HLG）/ JXL + SDR JPEG",
    dropMotionHint: "拖入一张 JPEG 照片和一段 MP4/MOV 视频，或点击选择",
    dropMotionSub: "同时支持普通 JPEG 与 UltraHDR（自动维护 GainMap 与 MPF）",
    clearAll: "清空",
    removeFile: "移除",
    roleHdr: "HDR 增益图",
    roleSdr: "SDR 本体",
    rolePhotoUhdr: "UltraHDR 照片",
    rolePhoto: "JPEG 照片",
    roleVideo: "视频片段",
    warnBothHdr:
      "两张图都是 HDR 输入，请提供一张 HDR 图像（增益图 JPEG / PNG / JXL）和一张普通 SDR JPEG。",
    warnNeitherHdr:
      "两张图均未识别为 HDR（需包含 ISO 21496-1 / XMP 增益图 JPEG，或 PQ/HLG/Linear PNG / JXL）。",
    warnNeedSdrJpeg: "SDR 本体必须是普通 JPEG 文件，以便无损复用原始码流。",
    warnResMismatch:
      "分辨率不一致：{a} 与 {b}，两张照片的像素尺寸必须完全相同。",
    warnNeedPhotoAndVideo: "请提供一张 JPEG 照片和一段 MP4/MOV 视频。",
    presetsLabel: "预设",
    presetBalanced: "均衡推荐",
    presetHigh: "高保真",
    presetCompact: "轻量单通道",
    gainmapQuality: "增益图质量",
    warnHighQ: "Q97–100 会让增益图体积暴涨，但画质提升微乎其微。",
    scale: "增益图分辨率",
    scaleFull: "1× 原尺寸",
    scaleHalf: "2× 减半",
    scaleQuarter: "4× 四分之一",
    targetPeak: "目标峰值（尼特）",
    targetPeakPlaceholder: "自动",
    targetPeakAutoWithVal: "自动（{nits} nits）",
    multichannel: "多通道 RGB 增益图",
    tooltipGainmapQuality: "嵌入增益图的 JPEG 质量（50-100）。",
    tooltipScale:
      "增益图缩放倍率。2×（长宽各半）最均衡，体积约为 1× 的四分之一。",
    tooltipTargetPeak: "可选的目标峰值亮度（尼特），留空则沿用原 HDR 峰值。",
    tooltipMultichannel:
      "三通道 RGB 增益图适合 HDR/SDR 分别调色；关闭则使用单通道灰度（体积更小）。",
    estOutput: "预估体积",
    runBake: "开始合成",
    running: "处理中…",
    outputName: "输出文件名",
    download: "下载",
    sendToMotion: "发送到动态照片",
    previewOutput: "成片预览",
    previewGainMap: "增益图预览",
    outputEmptyTitle: "输出体积与结构预览",
    outputEmptyDesc:
      "选好 HDR + SDR 两张图后点击合成，这里会展示精确文件大小、增益图占比、耗时与预览。",
    motionEmptyTitle: "动态照片输出",
    motionEmptyDesc:
      "选择一张照片（普通 JPEG 或 UltraHDR）和一段短视频，即可封装动态照片。",
    metricTotal: "输出大小",
    metricTime: "耗时",
    metricBase: "SDR 本体（无损）",
    metricGainMap: "增益图",
    metricVideo: "内嵌视频",
    metricPeak: "峰值",
    deltaVsSdr: "相比 SDR {delta}",
    logsToggle: "运行日志",
    logsPlaceholder: "日志会显示在这里…",
    outputAlt: "UltraHDR 输出",
    motionTitle: "动态照片（JPEG + MP4）",
    motionDescription:
      "将短 MP4/MOV 嵌入普通 JPEG 或 UltraHDR 容器（自动保留 GainMap 与 MPF 偏移）。",
    timestamp: "时间戳（微秒）",
    timestampPlaceholder: "0",
    tooltipTimestamp: "可选：运动开始的微秒偏移（默认 0）。",
    buildMotion: "生成动态照片",
    motionAlt: "动态照片",
    languageLabel: "语言",
    statusIdle: "空闲",
    statusPreparing: "准备中…",
    statusNeedTwoJpegs: "请选择一张 HDR 图像和一张 SDR JPEG",
    statusNeedPhotoVideo: "请选择照片和视频",
    statusDone: "完成",
    statusError: "错误",
    statusPreparingFs: "准备 WASI 文件系统…",
    statusFetchingWasm: "获取 wasm…",
    statusRunning: "运行 ultrahdr-bake…",
    statusRunningNative: "正在运行原生 GPU 管线…",
    statusOutputMissing: "输出文件缺失",
    wroteFile: "已写入 {file}",
    logErrorPrefix: "[错误]",
    batchTitle: "本地文件夹批量合成",
    batchDescription:
      "选择或拖入整个 Lightroom 导出目录，自动配对 HDR + SDR、跳过已导出文件，并在 Chrome/Edge 中直接写回磁盘。",
    batchSelectFolder: "选择文件夹",
    batchOutSameAsSdr: "输出：与原图同目录",
    batchOutPrefix: "输出",
    batchResetOutDir: "重置为与原图同目录",
    batchRescan: "重新扫描",
    batchStart: "开始批量合成 ({count})",
    batchStop: "停止",
    batchWriteDirect: "直写磁盘",
    batchWriteDownload: "仅下载模式",
    batchFsaaNotice:
      "当前浏览器不支持 File System Access API，合成结果将自动触发下载；建议使用 Chrome / Edge 获得直写磁盘体验。",
    batchPermDenied: "未获得目标文件夹的写入权限。",
    batchSkipExisting: "跳过已导出文件",
    batchSkipExistingDesc:
      "自动跳过已存在 *-merge.jpg 的配对（仍可勾选单行强制覆盖）。",
    batchStatPairs: "配对总数",
    batchStatPending: "待处理",
    batchStatSkipped: "已导出",
    batchStatIgnored: "已忽略输出",
    batchDropHint: "拖入 Lightroom 导出文件夹，或点击选择目录",
    batchDropSub:
      "通过 XMP OriginalDocumentID（含文件名回退）自动配对 SDR JPEG 与 HDR JPEG / 16 位 PNG / JXL，并自动忽略已有的 *-merge.jpg / *-motion.jpg。",
    batchReopenLast: "恢复上次目录「{name}」",
    batchScanning: "正在快速扫描文件头…",
    batchSelectPending: "仅选未导出",
    batchSelectAll: "全选",
    batchSelectNone: "全不选",
    batchSelectedSummary: "已选 {selected} / {total}",
    batchUnpairedCount: "{count} 张未配对",
    batchProcessingItem: "正在合成：{name}",
    batchFinished: "批量合成已完成",
    batchNoPairsTitle: "未找到可配对的 HDR + SDR 照片",
    batchNoPairsDesc:
      "请确认所选目录中包含分辨率一致的 SDR 普通 JPEG 与 HDR 图像（增益图 JPEG、16 位 PQ/HLG PNG 或 JXL）。",
    batchMatchStem: "文件名",
    batchStatusReady: "待处理",
    batchStatusSkipped: "已跳过",
    batchStatusOverwrite: "强制覆盖",
    batchStatusQueued: "排队中",
    batchStatusBaking: "合成中…",
    batchStatusDone: "已完成",
    batchStatusFailed: "失败",
  },
  "zh-TW": {
    headerTitle: "UltraHDR Studio",
    headerSubtitle:
      "在瀏覽器本機合成 UltraHDR 與動態照片——原 SDR 本體無損複用，不重壓縮。",
    repoLink: "專案首頁",
    statusLabel: "狀態",
    statusUsesShim: "WASI（libultrahdr）",
    statusUsesNative: "原生 GPU（WebGL2）",
    engineLabel: "引擎",
    engineNative: "原生 GPU（極速）",
    engineWasi: "WASI（libultrahdr）",
    tooltipEngine:
      "原生 GPU 使用瀏覽器原生 JPEG 解碼與 WebGL2 著色器（適合 30-60MP 大圖）；WASI 直接執行 libultrahdr。",
    tabBake: "UltraHDR 合成",
    tabBatch: "批次資料夾",
    tabMotion: "動態照片",
    bakeTitle: "HDR + SDR ➜ UltraHDR",
    bakeDescription:
      "拖入一張 HDR 影像（增益圖 JPEG、16 位元 PQ/HLG/Linear PNG 或 JPEG XL）與一張 SDR JPEG，自動辨識順序並無損複用 SDR 本體。",
    dropBakeHint: "拖入 HDR 與 SDR 影像，或點擊選擇檔案",
    dropBakeSub: "支援增益圖 JPEG / 16 位元 PNG（PQ/HLG）/ JXL + SDR JPEG",
    dropMotionHint: "拖入一張 JPEG 照片與一段 MP4/MOV 影片，或點擊選擇",
    dropMotionSub: "同時支援一般 JPEG 與 UltraHDR（自動保留 GainMap 與 MPF）",
    clearAll: "清除",
    removeFile: "移除",
    roleHdr: "HDR 增益圖",
    roleSdr: "SDR 本體",
    rolePhotoUhdr: "UltraHDR 照片",
    rolePhoto: "JPEG 照片",
    roleVideo: "影片片段",
    warnBothHdr:
      "兩張圖都是 HDR 輸入，請提供一張 HDR 影像（增益圖 JPEG / PNG / JXL）與一張一般 SDR JPEG。",
    warnNeitherHdr:
      "兩張圖皆未辨識為 HDR（需為 ISO 21496-1 / XMP 增益圖 JPEG，或 PQ/HLG/Linear PNG / JXL）。",
    warnNeedSdrJpeg: "SDR 本體必須是一般 JPEG 檔案，才能無損複用原始位元流。",
    warnResMismatch:
      "解析度不一致：{a} 與 {b}，兩張照片的像素尺寸必須完全相同。",
    warnNeedPhotoAndVideo: "請提供一張 JPEG 照片與一段 MP4/MOV 影片。",
    presetsLabel: "預設",
    presetBalanced: "均衡推薦",
    presetHigh: "高保真",
    presetCompact: "輕量單通道",
    gainmapQuality: "增益圖品質",
    warnHighQ: "Q97–100 會讓增益圖體積暴增，但畫質差異極小。",
    scale: "增益圖解析度",
    scaleFull: "1× 原尺寸",
    scaleHalf: "2× 減半",
    scaleQuarter: "4× 四分之一",
    targetPeak: "目標峰值（尼特）",
    targetPeakPlaceholder: "自動",
    targetPeakAutoWithVal: "自動（{nits} nits）",
    multichannel: "多通道 RGB 增益圖",
    tooltipGainmapQuality: "內嵌增益圖的 JPEG 品質（50-100）。",
    tooltipScale:
      "增益圖縮放倍率。2×（長寬各半）最均衡，體積約為 1× 的四分之一。",
    tooltipTargetPeak: "可選目標峰值亮度（尼特），留空則沿用原 HDR 峰值。",
    tooltipMultichannel:
      "三通道 RGB 適合 HDR/SDR 分開調色；關閉則為單通道灰階（更省空間）。",
    estOutput: "預估大小",
    runBake: "開始合成",
    running: "處理中…",
    outputName: "輸出檔名",
    download: "下載",
    sendToMotion: "傳送到動態照片",
    previewOutput: "成品預覽",
    previewGainMap: "增益圖預覽",
    outputEmptyTitle: "輸出大小與結構預覽",
    outputEmptyDesc:
      "選擇 HDR + SDR 兩張圖並點擊合成，即可查看實際檔案大小、增益圖占比、耗時與預覽。",
    motionEmptyTitle: "動態照片輸出",
    motionEmptyDesc:
      "選擇一張照片（一般 JPEG 或 UltraHDR）與一段短影片即可產生動態照片。",
    metricTotal: "輸出大小",
    metricTime: "耗時",
    metricBase: "SDR 本體（無損）",
    metricGainMap: "增益圖",
    metricVideo: "內嵌影片",
    metricPeak: "峰值",
    deltaVsSdr: "相比 SDR {delta}",
    logsToggle: "執行日誌",
    logsPlaceholder: "日誌會顯示在這裡…",
    outputAlt: "UltraHDR 輸出",
    motionTitle: "動態照片（JPEG + MP4）",
    motionDescription:
      "將短 MP4/MOV 內嵌到一般 JPEG 或 UltraHDR 容器（自動保留 GainMap 與 MPF）。",
    timestamp: "時間戳（微秒）",
    timestampPlaceholder: "0",
    tooltipTimestamp: "可選：動態開始的微秒位移（預設 0）。",
    buildMotion: "產生動態照片",
    motionAlt: "動態照片",
    languageLabel: "語言",
    statusIdle: "閒置",
    statusPreparing: "準備中…",
    statusNeedTwoJpegs: "請選擇一張 HDR 影像與一張 SDR JPEG",
    statusNeedPhotoVideo: "請選擇照片與影片",
    statusDone: "完成",
    statusError: "錯誤",
    statusPreparingFs: "準備 WASI 檔案系統…",
    statusFetchingWasm: "抓取 wasm…",
    statusRunning: "執行 ultrahdr-bake…",
    statusRunningNative: "正在執行原生 GPU 管線…",
    statusOutputMissing: "找不到輸出檔",
    wroteFile: "已寫入 {file}",
    logErrorPrefix: "[錯誤]",
    batchTitle: "本機資料夾批次合成",
    batchDescription:
      "選擇或拖入整個 Lightroom 匯出資料夾，自動配對 HDR + SDR、略過已匯出檔案，並在 Chrome/Edge 中直接寫回磁碟。",
    batchSelectFolder: "選擇資料夾",
    batchOutSameAsSdr: "輸出：與原圖同目錄",
    batchOutPrefix: "輸出",
    batchResetOutDir: "重設為與原圖同目錄",
    batchRescan: "重新掃描",
    batchStart: "開始批次合成 ({count})",
    batchStop: "停止",
    batchWriteDirect: "直寫磁碟",
    batchWriteDownload: "僅下載模式",
    batchFsaaNotice:
      "目前瀏覽器不支援 File System Access API，合成結果將自動下載；建議使用 Chrome / Edge 獲得直寫磁碟體驗。",
    batchPermDenied: "未取得目標資料夾的寫入權限。",
    batchSkipExisting: "略過已匯出檔案",
    batchSkipExistingDesc:
      "自動略過已存在 *-merge.jpg 的配對（仍可勾選單列強制覆寫）。",
    batchStatPairs: "配對總數",
    batchStatPending: "待處理",
    batchStatSkipped: "已匯出",
    batchStatIgnored: "已忽略輸出",
    batchDropHint: "拖入 Lightroom 匯出資料夾，或點擊選擇目錄",
    batchDropSub:
      "透過 XMP OriginalDocumentID（含檔名回退）自動配對 SDR JPEG 與 HDR JPEG / 16 位元 PNG / JXL，並自動忽略已有的 *-merge.jpg / *-motion.jpg。",
    batchReopenLast: "恢復上次目錄「{name}」",
    batchScanning: "正在快速掃描檔頭…",
    batchSelectPending: "僅選未匯出",
    batchSelectAll: "全選",
    batchSelectNone: "全不選",
    batchSelectedSummary: "已選 {selected} / {total}",
    batchUnpairedCount: "{count} 張未配對",
    batchProcessingItem: "正在合成：{name}",
    batchFinished: "批次合成已完成",
    batchNoPairsTitle: "未找到可配對的 HDR + SDR 照片",
    batchNoPairsDesc:
      "請確認所選目錄中包含解析度一致的 SDR 一般 JPEG 與 HDR 影像（增益圖 JPEG、16 位元 PQ/HLG PNG 或 JXL）。",
    batchMatchStem: "檔名",
    batchStatusReady: "待處理",
    batchStatusSkipped: "已略過",
    batchStatusOverwrite: "強制覆寫",
    batchStatusQueued: "排隊中",
    batchStatusBaking: "合成中…",
    batchStatusDone: "已完成",
    batchStatusFailed: "失敗",
  },
  ja: {
    headerTitle: "UltraHDR Studio",
    headerSubtitle:
      "ブラウザ内で UltraHDR JPEG とモーションフォトを作成。SDR ベース画像は無劣化のまま再利用されます。",
    repoLink: "リポジトリ",
    statusLabel: "ステータス",
    statusUsesShim: "WASI (libultrahdr)",
    statusUsesNative: "ネイティブ GPU (WebGL2)",
    engineLabel: "エンジン",
    engineNative: "ネイティブ GPU（高速）",
    engineWasi: "WASI (libultrahdr)",
    tooltipEngine:
      "ネイティブ GPU はブラウザの JPEG デコードと WebGL2 シェーダを使用（高画素写真向け）。WASI は libultrahdr を直接実行します。",
    tabBake: "UltraHDR ベイク",
    tabBatch: "フォルダ一括",
    tabMotion: "モーションフォト",
    bakeTitle: "HDR + SDR ➜ UltraHDR",
    bakeDescription:
      "HDR 画像（ゲインマップ JPEG、16-bit PQ/HLG/Linear PNG、または JPEG XL）と SDR JPEG をドロップ。順序は自動判定され、SDR 本体は無劣化保持されます。",
    dropBakeHint: "HDR と SDR の画像をドロップ、またはクリックして選択",
    dropBakeSub: "GainMap JPEG / 16-bit PNG (PQ/HLG) / JXL + SDR JPEG に対応",
    dropMotionHint: "JPEG 写真と MP4/MOV 動画をドロップ、またはクリック",
    dropMotionSub: "通常の JPEG と UltraHDR JPEG の両方に対応",
    clearAll: "クリア",
    removeFile: "削除",
    roleHdr: "HDR ゲインマップ",
    roleSdr: "SDR ベース",
    rolePhotoUhdr: "UltraHDR 写真",
    rolePhoto: "JPEG 写真",
    roleVideo: "動画クリップ",
    warnBothHdr:
      "両方のファイルが HDR 入力です。HDR 画像（GainMap JPEG / PNG / JXL）1 枚と通常の SDR JPEG 1 枚を選択してください。",
    warnNeitherHdr:
      "HDR 画像が検出されませんでした（ISO 21496-1 / XMP ゲインマップ JPEG、または PQ/HLG/Linear PNG / JXL が必要です）。",
    warnNeedSdrJpeg:
      "SDR ベース画像は無劣化保持のため通常の JPEG ファイルである必要があります。",
    warnResMismatch:
      "解像度が一致しません: {a} と {b}。同じサイズの画像を指定してください。",
    warnNeedPhotoAndVideo:
      "JPEG 写真 1 枚と MP4/MOV 動画 1 本を選択してください。",
    presetsLabel: "プリセット",
    presetBalanced: "バランス推奨",
    presetHigh: "高画質",
    presetCompact: "軽量モノクロ",
    gainmapQuality: "ゲインマップ品質",
    warnHighQ: "Q97–100 は画質向上に対してファイルサイズが急増します。",
    scale: "ゲインマップ解像度",
    scaleFull: "1× フル",
    scaleHalf: "2× 1/2",
    scaleQuarter: "4× 1/4",
    targetPeak: "目標ピーク（ニット）",
    targetPeakPlaceholder: "自動",
    targetPeakAutoWithVal: "自動 ({nits} nits)",
    multichannel: "マルチチャネル RGB ゲインマップ",
    tooltipGainmapQuality: "埋め込むゲインマップの JPEG 品質 (50-100)。",
    tooltipScale:
      "ゲインマップ縮小倍率。2×（縦横半分）が標準的で 1× より約 4 倍軽量です。",
    tooltipTargetPeak:
      "任意の目標ピーク輝度 (nit)。空欄で元 HDR から自動継承。",
    tooltipMultichannel:
      "RGB 独立チャネルで符号化（HDR/SDR で色味が異なる場合に有効）。オフで単チャネル輝度のみ。",
    estOutput: "推定サイズ",
    runBake: "ベイクを実行",
    running: "処理中…",
    outputName: "出力ファイル名",
    download: "ダウンロード",
    sendToMotion: "モーションフォトへ送る",
    previewOutput: "出力プレビュー",
    previewGainMap: "ゲインマップ",
    outputEmptyTitle: "出力サイズと構造プレビュー",
    outputEmptyDesc:
      "HDR + SDR を選んで実行すると、正確なファイルサイズ・ゲインマップ比率・処理時間・プレビューが表示されます。",
    motionEmptyTitle: "モーションフォト出力",
    motionEmptyDesc:
      "写真（通常または UltraHDR JPEG）と短い動画を選ぶとモーションフォトを作成します。",
    metricTotal: "出力サイズ",
    metricTime: "処理時間",
    metricBase: "SDR ベース（無劣化）",
    metricGainMap: "ゲインマップ",
    metricVideo: "埋め込み動画",
    metricPeak: "ピーク",
    deltaVsSdr: "SDR 比 {delta}",
    logsToggle: "診断ログ",
    logsPlaceholder: "ログはここに表示されます…",
    outputAlt: "UltraHDR 出力",
    motionTitle: "モーションフォト（JPEG + MP4）",
    motionDescription:
      "短い MP4/MOV を通常 JPEG または UltraHDR コンテナに埋め込みます（GainMap と MPF を維持）。",
    timestamp: "タイムスタンプ（µs）",
    timestampPlaceholder: "0",
    tooltipTimestamp:
      "任意: モーション開始のマイクロ秒オフセット（デフォルト 0）。",
    buildMotion: "モーションフォトを作成",
    motionAlt: "モーションフォト",
    languageLabel: "言語",
    statusIdle: "待機中",
    statusPreparing: "準備中…",
    statusNeedTwoJpegs: "HDR 画像と SDR JPEG の 2 枚を選択してください",
    statusNeedPhotoVideo: "写真と動画を選択してください",
    statusDone: "完了",
    statusError: "エラー",
    statusPreparingFs: "WASI ファイルシステムを準備中…",
    statusFetchingWasm: "wasm を取得中…",
    statusRunning: "ultrahdr-bake 実行中…",
    statusRunningNative: "ネイティブ GPU パイプライン実行中…",
    statusOutputMissing: "出力ファイルが見つかりません",
    wroteFile: "{file} を書き出しました",
    logErrorPrefix: "[エラー]",
    batchTitle: "ローカルフォルダ一括生成",
    batchDescription:
      "Lightroom 書き出しフォルダを選択またはドロップすると HDR + SDR を自動ペアリングし、既存出力をスキップして直接書き出します。",
    batchSelectFolder: "フォルダを選択",
    batchOutSameAsSdr: "出力：SDR と同じフォルダ",
    batchOutPrefix: "出力",
    batchResetOutDir: "SDR と同じフォルダに戻す",
    batchRescan: "再スキャン",
    batchStart: "一括生成 ({count})",
    batchStop: "停止",
    batchWriteDirect: "直接書き出し",
    batchWriteDownload: "ダウンロードモード",
    batchFsaaNotice:
      "このブラウザは File System Access API に非対応です。出力は自動ダウンロードされます（Chrome / Edge で直接書き出し可能）。",
    batchPermDenied: "対象フォルダへの書き込み権限が拒否されました。",
    batchSkipExisting: "書き出し済みをスキップ",
    batchSkipExistingDesc:
      "*-merge.jpg が既に存在するペアを自動でスキップします（個別チェックで上書き可能）。",
    batchStatPairs: "ペア数",
    batchStatPending: "未処理",
    batchStatSkipped: "既存",
    batchStatIgnored: "無視した出力",
    batchDropHint: "書き出しフォルダをドロップ、またはフォルダを選択",
    batchDropSub:
      "XMP OriginalDocumentID（ファイル名フォールバック付き）で SDR JPEG と HDR JPEG / 16-bit PNG / JXL を自動ペアリングし、既存の *-merge.jpg / *-motion.jpg を無視します。",
    batchReopenLast: "前回のフォルダ「{name}」を開く",
    batchScanning: "ヘッダーを高速スキャン中…",
    batchSelectPending: "未処理のみ選択",
    batchSelectAll: "すべて選択",
    batchSelectNone: "選択解除",
    batchSelectedSummary: "{selected} / {total} 選択中",
    batchUnpairedCount: "未ペア {count} 件",
    batchProcessingItem: "生成中：{name}",
    batchFinished: "一括処理が完了しました",
    batchNoPairsTitle: "HDR + SDR ペアが見つかりません",
    batchNoPairsDesc:
      "同一解像度の SDR JPEG と HDR 画像（ゲインマップ JPEG、16-bit PQ/HLG PNG、または JXL）が含まれているか確認してください。",
    batchMatchStem: "ファイル名",
    batchStatusReady: "待機",
    batchStatusSkipped: "スキップ",
    batchStatusOverwrite: "上書き",
    batchStatusQueued: "キュー待ち",
    batchStatusBaking: "生成中…",
    batchStatusDone: "完了",
    batchStatusFailed: "失敗",
  },
  ko: {
    headerTitle: "UltraHDR Studio",
    headerSubtitle:
      "브라우저에서 로컬로 UltraHDR JPEG 및 모션 포토를 생성합니다 — SDR 원본은 무손실 유지됩니다.",
    repoLink: "저장소",
    statusLabel: "상태",
    statusUsesShim: "WASI (libultrahdr)",
    statusUsesNative: "네이티브 GPU (WebGL2)",
    engineLabel: "엔진",
    engineNative: "네이티브 GPU (빠름)",
    engineWasi: "WASI (libultrahdr)",
    tooltipEngine:
      "네이티브 GPU는 브라우저 JPEG 디코딩과 WebGL2 셰이더를 사용(30-60MP에 최적), WASI는 libultrahdr를 직접 실행합니다.",
    tabBake: "UltraHDR 베이크",
    tabBatch: "폴더 일괄 처리",
    tabMotion: "모션 포토",
    bakeTitle: "HDR + SDR ➜ UltraHDR",
    bakeDescription:
      "HDR 이미지(게인맵 JPEG, 16비트 PQ/HLG/Linear PNG 또는 JPEG XL)와 SDR JPEG를 드롭하세요. 순서를 자동 감지하며 SDR 원본 스트림은 무손실 유지됩니다.",
    dropBakeHint: "HDR + SDR 이미지를 드롭하거나 클릭하여 선택",
    dropBakeSub: "GainMap JPEG / 16비트 PNG (PQ/HLG) / JXL + SDR JPEG 지원",
    dropMotionHint: "JPEG 사진과 MP4/MOV 영상을 드롭하거나 클릭하여 선택",
    dropMotionSub: "일반 JPEG 및 UltraHDR JPEG 모두 지원",
    clearAll: "초기화",
    removeFile: "제거",
    roleHdr: "HDR 게인맵",
    roleSdr: "SDR 원본",
    rolePhotoUhdr: "UltraHDR 사진",
    rolePhoto: "JPEG 사진",
    roleVideo: "영상 클립",
    warnBothHdr:
      "두 파일 모두 HDR 입력입니다. HDR 이미지(GainMap JPEG / PNG / JXL) 1장과 일반 SDR JPEG 1장을 선택하세요.",
    warnNeitherHdr:
      "HDR 입력이 감지되지 않았습니다(ISO 21496-1 / XMP 게인맵 JPEG 또는 PQ/HLG/Linear PNG / JXL 필요).",
    warnNeedSdrJpeg:
      "무손실 비트스트림 유지를 위해 SDR 원본은 일반 JPEG 파일이어야 합니다.",
    warnResMismatch:
      "해상도 불일치: {a} vs {b}. 두 사진의 크기가 동일해야 합니다.",
    warnNeedPhotoAndVideo: "JPEG 사진 1장과 MP4/MOV 영상 1개를 선택하세요.",
    presetsLabel: "프리셋",
    presetBalanced: "균형 (추천)",
    presetHigh: "고화질",
    presetCompact: "경량 단채널",
    gainmapQuality: "게인맵 품질",
    warnHighQ: "Q97–100은 화질 차이 대비 용량이 급격히 커집니다.",
    scale: "게인맵 해상도",
    scaleFull: "1× 원본",
    scaleHalf: "2× 절반",
    scaleQuarter: "4× 1/4",
    targetPeak: "목표 피크 (니트)",
    targetPeakPlaceholder: "자동",
    targetPeakAutoWithVal: "자동 ({nits} nits)",
    multichannel: "멀티 채널 RGB 게인맵",
    tooltipGainmapQuality: "삽입될 게인맵의 JPEG 품질 (50-100).",
    tooltipScale: "게인맵 축소 배율. 2×(가로세로 절반)가 가장 균형적입니다.",
    tooltipTargetPeak:
      "선택: 목표 피크 휘도(니트). 비우면 원본 HDR에서 자동 상속.",
    tooltipMultichannel:
      "RGB 독립 채널로 인코딩(HDR/SDR 색감이 다를 때 유리). 끄면 단채널 휘도만 사용.",
    estOutput: "예상 크기",
    runBake: "베이크 실행",
    running: "처리 중…",
    outputName: "출력 파일 이름",
    download: "다운로드",
    sendToMotion: "모션 포토로 보내기",
    previewOutput: "결과 미리보기",
    previewGainMap: "게인맵 미리보기",
    outputEmptyTitle: "출력 크기 및 구조 미리보기",
    outputEmptyDesc:
      "HDR + SDR 이미지를 선택하고 실행하면 정확한 출력 용량, 게인맵 비율, 소요 시간 및 미리보기가 표시됩니다.",
    motionEmptyTitle: "모션 포토 출력",
    motionEmptyDesc:
      "사진(일반 또는 UltraHDR JPEG)과 짧은 영상을 선택해 모션 포토를 생성하세요.",
    metricTotal: "출력 크기",
    metricTime: "소요 시간",
    metricBase: "SDR 원본 (무손실)",
    metricGainMap: "게인맵",
    metricVideo: "삽입된 영상",
    metricPeak: "피크",
    deltaVsSdr: "SDR 대비 {delta}",
    logsToggle: "진단 로그",
    logsPlaceholder: "로그가 여기 표시됩니다…",
    outputAlt: "UltraHDR 출력",
    motionTitle: "모션 포토 (JPEG + MP4)",
    motionDescription:
      "짧은 MP4/MOV를 일반 JPEG 또는 UltraHDR 컨테이너에 삽입합니다(GainMap 및 MPF 유지).",
    timestamp: "타임스탬프 (µs)",
    timestampPlaceholder: "0",
    tooltipTimestamp: "선택: 모션 시작 마이크로초 오프셋(기본 0).",
    buildMotion: "모션 포토 생성",
    motionAlt: "모션 포토",
    languageLabel: "언어",
    statusIdle: "대기 중",
    statusPreparing: "준비 중…",
    statusNeedTwoJpegs: "HDR 파일 1개와 SDR JPEG 1개를 선택하세요",
    statusNeedPhotoVideo: "사진과 영상을 선택하세요",
    statusDone: "완료",
    statusError: "오류",
    statusPreparingFs: "WASI 파일 시스템 준비 중…",
    statusFetchingWasm: "wasm 가져오는 중…",
    statusRunning: "ultrahdr-bake 실행 중…",
    statusRunningNative: "네이티브 GPU 파이프라인 실행 중…",
    statusOutputMissing: "출력 파일이 없습니다",
    wroteFile: "{file} 저장 완료",
    logErrorPrefix: "[오류]",
    batchTitle: "로컬 폴더 일괄 생성",
    batchDescription:
      "Lightroom 내보내기 폴더를 선택하거나 드롭하면 HDR + SDR을 자동 매칭하고 기존 출력은 건너뛴 뒤 디스크에 바로 저장합니다.",
    batchSelectFolder: "폴더 열기",
    batchOutSameAsSdr: "출력: SDR과 같은 폴더",
    batchOutPrefix: "출력",
    batchResetOutDir: "SDR과 같은 폴더로 초기화",
    batchRescan: "다시 스캔",
    batchStart: "일괄 생성 ({count})",
    batchStop: "중지",
    batchWriteDirect: "디스크 직접 쓰기",
    batchWriteDownload: "다운로드 모드",
    batchFsaaNotice:
      "이 브라우저는 File System Access API를 지원하지 않아 자동 다운로드로 저장됩니다. Chrome / Edge에서 디스크 직접 쓰기를 지원합니다.",
    batchPermDenied: "선택한 폴더에 대한 쓰기 권한이 거부되었습니다.",
    batchSkipExisting: "이미 내보낸 파일 건너뛰기",
    batchSkipExistingDesc:
      "*-merge.jpg가 이미 있는 항목을 자동으로 건너뜁니다(개별 체크로 덮어쓰기 가능).",
    batchStatPairs: "매칭 쌍",
    batchStatPending: "대기",
    batchStatSkipped: "기존 완료",
    batchStatIgnored: "무시된 출력",
    batchDropHint: "내보내기 폴더를 드롭하거나 폴더 열기를 클릭하세요",
    batchDropSub:
      "XMP OriginalDocumentID(파일명 폴백 포함)로 SDR JPEG와 HDR JPEG / 16비트 PNG / JXL을 자동 매칭하고 기존 *-merge.jpg / *-motion.jpg는 무시합니다.",
    batchReopenLast: "이전 폴더 “{name}” 다시 열기",
    batchScanning: "파일 헤더 빠르게 스캔 중…",
    batchSelectPending: "미처리만 선택",
    batchSelectAll: "전체 선택",
    batchSelectNone: "선택 해제",
    batchSelectedSummary: "{selected} / {total} 선택됨",
    batchUnpairedCount: "미매칭 {count}개",
    batchProcessingItem: "생성 중: {name}",
    batchFinished: "일괄 처리 완료",
    batchNoPairsTitle: "HDR + SDR 쌍을 찾지 못했습니다",
    batchNoPairsDesc:
      "해상도가 동일한 SDR JPEG와 HDR 파일(게인맵 JPEG, 16비트 PQ/HLG PNG 또는 JXL)이 폴더에 들어 있는지 확인하세요.",
    batchMatchStem: "파일명",
    batchStatusReady: "대기",
    batchStatusSkipped: "건너뜀",
    batchStatusOverwrite: "덮어쓰기",
    batchStatusQueued: "대기열",
    batchStatusBaking: "생성 중…",
    batchStatusDone: "완료",
    batchStatusFailed: "실패",
  },
};

export type TranslationKey = keyof typeof translations.en;

const statusKeyByMessage: Record<string, TranslationKey> = {
  "Preparing WASI FS…": "statusPreparingFs",
  "Fetching wasm…": "statusFetchingWasm",
  "Running ultrahdr-bake…": "statusRunning",
  "Running native GPU pipeline…": "statusRunningNative",
  "Output file missing": "statusOutputMissing",
};

export function statusKeyFromMessage(
  message: string,
): TranslationKey | undefined {
  return statusKeyByMessage[message];
}

const languageLabels: Record<Lang, string> = {
  en: "English",
  "zh-CN": "简体中文",
  "zh-TW": "繁體中文",
  ja: "日本語",
  ko: "한국어",
};

export const supportedLanguages: { value: Lang; label: string }[] = [
  { value: "en", label: languageLabels.en },
  { value: "zh-CN", label: languageLabels["zh-CN"] },
  { value: "zh-TW", label: languageLabels["zh-TW"] },
  { value: "ja", label: languageLabels.ja },
  { value: "ko", label: languageLabels.ko },
];

type I18nContextValue = {
  lang: Lang;
  setLang: (lang: Lang) => void;
  t: (key: TranslationKey, params?: Record<string, string | number>) => string;
  translateStatus: (message: string) => string;
};

const I18nContext = React.createContext<I18nContextValue | undefined>(
  undefined,
);

function interpolate(
  template: string,
  params?: Record<string, string | number>,
) {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (_, name) =>
    params[name] !== undefined ? String(params[name]) : `{${name}}`,
  );
}

function matchLang(value?: string): Lang | undefined {
  if (!value) return undefined;
  const lower = value.toLowerCase();
  if (lower.startsWith("zh-cn") || lower.startsWith("zh-hans")) return "zh-CN";
  if (lower.startsWith("zh-tw") || lower.startsWith("zh-hant")) return "zh-TW";
  if (lower.startsWith("ja")) return "ja";
  if (lower.startsWith("ko")) return "ko";
  if (lower.startsWith("en")) return "en";
  return undefined;
}

function detectInitialLang(): Lang {
  if (typeof localStorage !== "undefined") {
    const cached = localStorage.getItem("ultrahdr-lang");
    const matched = matchLang(cached || undefined);
    if (matched) return matched;
  }
  if (typeof navigator !== "undefined") {
    const navLangs = navigator.languages || [navigator.language];
    for (const val of navLangs) {
      const matched = matchLang(val);
      if (matched) return matched;
    }
  }
  return "en";
}

export function I18nProvider({ children }: { children: React.ReactNode }) {
  const [lang, setLangState] = React.useState<Lang>(() => detectInitialLang());

  const setLang = React.useCallback((value: Lang) => {
    setLangState(value);
    if (typeof localStorage !== "undefined") {
      localStorage.setItem("ultrahdr-lang", value);
    }
  }, []);

  const t = React.useCallback(
    (key: TranslationKey, params?: Record<string, string | number>) => {
      const dict = translations[lang] || translations.en;
      const fallback = translations.en;
      const template = dict[key] ?? fallback[key] ?? key;
      return interpolate(template, params);
    },
    [lang],
  );

  const translateStatus = React.useCallback(
    (message: string) => {
      const key = statusKeyFromMessage(message);
      if (key) return t(key);
      return message;
    },
    [t],
  );

  return (
    <I18nContext.Provider value={{ lang, setLang, t, translateStatus }}>
      {children}
    </I18nContext.Provider>
  );
}

export function useI18n() {
  const ctx = React.useContext(I18nContext);
  if (!ctx) {
    throw new Error("useI18n must be used within I18nProvider");
  }
  return ctx;
}
