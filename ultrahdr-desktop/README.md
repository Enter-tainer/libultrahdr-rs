# UltraHDR 暗房 (Desktop Studio)

Native desktop batch UltraHDR Darkroom Studio built with [`gpui-kit`](https://github.com/longbridge/gpui-kit), `wgpu 31`, and a pure-Rust multi-core engine (`zune-jpeg` + `jpeg-encoder` + `rayon`, zero CMake/nasm dependency).

## Features
- **True Windows HDR preview (`wgpu 31` + DX12 scRGB)**: Embeds a borderless `Rgba16Float` + `ExtendedSrgbLinear` child viewport inside the GPUI window, querying per-monitor HDR status and SDR white level via `DisplayConfig` (falls back gracefully to sRGB on SDR displays).
- **Instant preview modes on the same photo**: Switch between **HDR**, **SDR**, **Split Compare** (drag divider), and **GainMap**, plus toggle between source HDR and baked output (`Space` toggles HDR/SDR, `H`/`S`/`C`/`G` switch modes, `Up`/`Down` navigate the queue).
- **macOS EDR HDR preview**: Embeds a `CAMetalLayer` through GPUI `NativeView` and presents an `Rgba16Float` / `ExtendedSrgbLinear` wgpu surface, reusing the native HDR preview shader for true EDR output. Mapping follows Apple's display-referred EDR model: `1.0` stays at the current SDR reference white, current EDR headroom is queried dynamically, and highlights above `1.0` are compressed smoothly into the available headroom. Unsupported displays fall back to CPU SDR tone-mapping, synthesized gain maps, split compare, and drag/touch scrolling in the right settings pane.
- **Chinese Darkroom 3-column UI**: Photo queue (left), true HDR preview stage (center), presets/options/details (right).
- **Drag & drop & auto-pairing**: Drop entire Lightroom export folders or JPEG files; pairs HDR + SDR via XMP `OriginalDocumentID` (with stem fallback stripping `-2` / `-hdr` / `-sdr`).
- **Skips existing exports**: Ignores `*-merge.jpg` / `*-motion.jpg` during scanning and skips already-exported pairs by default (can be toggled globally or overridden per photo).
- **Lossless SDR passthrough**: Reuses the original SDR JPEG scan stream (preserves 4:4:4, DQT, EXIF, ICC profile).
- **GPU compute + CPU Rayon fallback**: 2-pass WGSL compute GainMap baking on `wgpu` with automatic fallback to multi-core Rayon CPU when image size exceeds GPU limits.
- **No console window on Windows release builds**: Uses `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`.

## Build & Run
```bash
cargo build --manifest-path ultrahdr-desktop/Cargo.toml --release
cargo run --manifest-path ultrahdr-desktop/Cargo.toml --release -- "path/to/export/folder"
```

## Install to Windows Start Menu
```powershell
$installDir = "$env:LOCALAPPDATA\Programs\UltraHDR Studio"
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -Force "ultrahdr-desktop\target\release\ultrahdr-desktop.exe" "$installDir\ultrahdr-desktop.exe"

$shortcutPath = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\UltraHDR 暗房.lnk"
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($shortcutPath)
$shortcut.TargetPath = "$installDir\ultrahdr-desktop.exe"
$shortcut.WorkingDirectory = $installDir
$shortcut.Description = "UltraHDR 暗房 - 批量 GainMap 合成与 HDR 预览"
$shortcut.Save()
```

## Tests & Lint
```bash
cargo test --manifest-path ultrahdr-desktop/Cargo.toml
cargo clippy --manifest-path ultrahdr-desktop/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path ultrahdr-desktop/Cargo.toml -- --check
```
