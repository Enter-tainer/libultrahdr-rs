# UltraHDR browser demo (Native GPU + WASI)

Minimal web app that bakes UltraHDR JPEGs and Motion Photos entirely client-side:
- **Native GPU (default)**: uses browser-native JPEG decoding (`createImageBitmap`), WebGL2 shaders for GainMap computation, and lossless pure-TS ISO 21496-1 / XMP / MPF / Motion Photo muxing (~0.5–0.8s for 30MP camera photos).
- **WASI (`libultrahdr`)**: runs the `ultrahdr-bake` WASI binary via `@bjorn3/browser_wasi_shim` (selectable in the UI and used as an automatic fallback if WebGL2 float targets are unavailable).

## Prereqs
- Node 18+ / pnpm
- Build the WASI binary: `cargo build --target wasm32-wasip1 -p ultrahdr-bake --release`

## Setup
1. Install deps (requires network):
   ```bash
   pnpm install
   ```
2. Build wasm binary if not present:
   ```bash
   cargo build --target wasm32-wasip1 -p ultrahdr-bake --release
   ```
3. Copy wasm + run locally (copy is automatic in scripts):
   ```bash
   pnpm dev      # copies wasm then starts Vite
   # or
   pnpm build    # copies wasm then builds static assets
   ```
   Open the URL Vite prints, choose two JPEGs, and download the baked output.

Notes:
- The WASI build currently imports `setjmp/longjmp`; the demo stubs those imports in JS.
- If you see fs errors in the browser, ensure `@bjorn3/browser_wasi_shim` is installed and the wasm file is present at `/ultrahdr-bake.wasm`.
- `pnpm wasm:copy` copies the built wasm to `public/ultrahdr-bake.wasm` (ignored in git).
