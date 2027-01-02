//! GPUI Kit desktop UI for the Chinese "UltraHDR 暗房" studio.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, Icon, TitleBar};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
#[cfg(windows)]
use raw_window_handle::RawWindowHandle;

use crate::baker::{BakeConfig, BakeOutcome, bake_pair_with_gpu};
use crate::gpu::GpuContext;
#[cfg(windows)]
use crate::hdr_viewport::query_window_display_hdr;
use crate::hdr_viewport::{
    DecodedPreview, DisplayHdrInfo, FallbackPreviewFiles, HdrViewport, PreviewMode,
    decode_preview_pair, write_fallback_preview,
};
use crate::scanner::{DetectedPair, ScanReport, compute_output_path, scan_inputs};

const COL_CANVAS: u32 = 0x08090C;
const COL_SIDEBAR: u32 = 0x0F1115;
const COL_WELL: u32 = 0x0B0D11;
const COL_CARD: u32 = 0x151820;
const COL_HOVER: u32 = 0x1C202A;
const COL_ACTIVE: u32 = 0x262C3A;
const COL_BORDER: u32 = 0x1F2430;
const COL_BORDER_STRONG: u32 = 0x333B4D;
const COL_TEXT: u32 = 0xF1F3F7;
const COL_SECONDARY: u32 = 0x9CA3B2;
const COL_MUTED: u32 = 0x676F80;
const COL_AMBER: u32 = 0xF59E0B;
const COL_BLUE: u32 = 0x3B82F6;
const COL_GREEN: u32 = 0x10B981;
const COL_RED: u32 = 0xEF4444;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewSource {
    SourceHdr,
    Output,
}

#[derive(Debug, Clone)]
enum RowStatus {
    Ready,
    Skipped,
    Queued,
    Baking,
    Done(BakeOutcome),
    Failed(String),
}

struct PairRow {
    pair: DetectedPair,
    selected: bool,
    status: RowStatus,
}

enum BatchEvent {
    Started(usize),
    Done(usize, BakeOutcome),
    Failed(usize, String),
    Finished { cancelled: bool },
}

enum PreviewLoadResult {
    Native(DecodedPreview),
    Fallback(FallbackPreviewFiles),
}

#[derive(Clone, Copy)]
struct SettingsDrag {
    start_y: Pixels,
    start_x: Pixels,
    start_offset_x: Pixels,
    start_offset_y: Pixels,
    moved: bool,
}

#[derive(Clone, Copy)]
struct Preset {
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    config: BakeConfig,
}

const PRESETS: [Preset; 3] = [
    Preset {
        id: "preset-balanced",
        title: "均衡推荐",
        desc: "2× Q90 4:4:4 RGB",
        config: BakeConfig {
            gainmap_quality: 90,
            scale: 2,
            multichannel: true,
            target_peak_nits: None,
        },
    },
    Preset {
        id: "preset-fidelity",
        title: "极致画质",
        desc: "1× Q95 4:4:4 RGB",
        config: BakeConfig {
            gainmap_quality: 95,
            scale: 1,
            multichannel: true,
            target_peak_nits: None,
        },
    },
    Preset {
        id: "preset-compact",
        title: "轻量紧凑",
        desc: "2× Q85 4:0:0 灰度",
        config: BakeConfig {
            gainmap_quality: 85,
            scale: 2,
            multichannel: false,
            target_peak_nits: None,
        },
    },
];

#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Danger,
    Outline,
    Ghost,
}

fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: BtnKind,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    action_button_with_icon(id, None, label, kind, disabled, on_click)
}

fn action_button_with_icon(
    id: impl Into<ElementId>,
    icon: Option<LucideIcon>,
    label: impl Into<SharedString>,
    kind: BtnKind,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    let (bg, hover_bg, fg, border_col) = match kind {
        BtnKind::Primary => (rgb(COL_BLUE), rgb(0x2563EB), rgb(0xFFFFFF), rgb(COL_BLUE)),
        BtnKind::Danger => (rgb(COL_RED), rgb(0xDC2626), rgb(0xFFFFFF), rgb(COL_RED)),
        BtnKind::Outline => (
            rgb(COL_CARD),
            rgb(COL_HOVER),
            rgb(COL_TEXT),
            rgb(COL_BORDER),
        ),
        BtnKind::Ghost => (
            rgb(COL_SIDEBAR),
            rgb(COL_HOVER),
            rgb(COL_SECONDARY),
            rgb(COL_SIDEBAR),
        ),
    };
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(28.))
        .px(px(10.))
        .rounded_lg()
        .border_1()
        .border_color(border_col)
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .when_some(icon, |this, ic| {
            this.child(Icon::new(ic).size(px(13.)).text_color(fg))
        })
        .child(label)
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled, |this| {
            this.cursor_pointer().hover(move |style| style.bg(hover_bg))
        });
    if !disabled {
        el = el.on_click(on_click);
    }
    el.into_any_element()
}

fn seg_button(
    id: impl Into<ElementId>,
    icon: Option<LucideIcon>,
    label: &'static str,
    active: bool,
    amber: bool,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (bg, fg) = if active {
        if amber {
            (rgb(COL_AMBER), rgb(COL_CANVAS))
        } else {
            (rgb(COL_ACTIVE), rgb(COL_TEXT))
        }
    } else {
        (rgb(COL_WELL), rgb(COL_SECONDARY))
    };
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(26.))
        .px(px(10.))
        .rounded_md()
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .when_some(icon, |this, ic| {
            this.child(Icon::new(ic).size(px(13.)).text_color(fg))
        })
        .child(label)
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled && !active, |this| {
            this.cursor_pointer()
                .hover(|style| style.bg(rgb(COL_HOVER)).text_color(rgb(COL_TEXT)))
        })
        .when(!disabled && active, |this| this.cursor_pointer());
    if !disabled {
        el = el.on_click(on_click);
    }
    el.into_any_element()
}

fn param_seg_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    let mut el = div()
        .id(id)
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_center()
        .h(px(26.))
        .rounded_md()
        .border_1()
        .border_color(if active {
            rgb(COL_BORDER_STRONG)
        } else {
            rgb(COL_WELL)
        })
        .bg(if active {
            rgb(COL_ACTIVE)
        } else {
            rgb(COL_WELL)
        })
        .text_color(if active {
            rgb(COL_TEXT)
        } else {
            rgb(COL_SECONDARY)
        })
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .child(label)
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled && !active, |this| {
            this.cursor_pointer()
                .hover(|style| style.bg(rgb(COL_HOVER)).text_color(rgb(COL_TEXT)))
        })
        .when(!disabled && active, |this| this.cursor_pointer());
    if !disabled {
        el = el.on_click(on_click);
    }
    el.into_any_element()
}

fn darkroom_switch(
    id: impl Into<ElementId>,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .w(px(34.))
        .h(px(19.))
        .p(px(2.))
        .rounded_full()
        .border_1()
        .border_color(if checked {
            rgb(0x3B82F6)
        } else {
            rgb(COL_BORDER_STRONG)
        })
        .bg(if checked {
            rgb(0x2563EB)
        } else {
            rgb(COL_CARD)
        })
        .when(checked, |this| this.justify_end())
        .when(!checked, |this| this.justify_start())
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled, |this| this.cursor_pointer())
        .child(div().w(px(13.)).h(px(13.)).rounded_full().bg(if checked {
            rgb(0xF8FAFC)
        } else {
            rgb(COL_SECONDARY)
        }));
    if !disabled {
        el = el.on_click(on_toggle);
    }
    el.into_any_element()
}

fn badge(label: impl Into<SharedString>, fg: Rgba, bg: Rgba) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .child(label)
        .into_any_element()
}

fn icon_badge(icon: LucideIcon, label: impl Into<SharedString>, fg: Rgba, bg: Rgba) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px(px(8.))
        .py(px(2.5))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .child(Icon::new(icon).size(px(12.)).text_color(fg))
        .child(label)
        .into_any_element()
}

fn section_title(title: &'static str) -> AnyElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(COL_SECONDARY))
        .child(title)
        .into_any_element()
}

fn meta_row(label: &'static str, value: String) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap_2()
        .text_xs()
        .child(
            div()
                .w(px(78.))
                .flex_shrink_0()
                .text_color(rgb(COL_MUTED))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(rgb(COL_SECONDARY))
                .child(value),
        )
        .into_any_element()
}

type ViewportSlot = Rc<RefCell<Option<HdrViewport>>>;

pub struct StudioApp {
    input_roots: Vec<PathBuf>,
    output_dir: Option<PathBuf>,
    config: BakeConfig,
    skip_existing: bool,
    use_gpu_bake: bool,
    rows: Vec<PairRow>,
    selected_index: Option<usize>,
    mode: PreviewMode,
    preview_source: PreviewSource,
    split_pos: f32,
    dragging_split: bool,
    focus_handle: FocusHandle,
    gpu: Option<Arc<GpuContext>>,
    gpu_label: String,
    viewport: ViewportSlot,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    display_info: Rc<Cell<DisplayHdrInfo>>,
    preview_req_id: u64,
    preview_loading: bool,
    preview_error: Option<String>,
    fallback_preview: Option<FallbackPreviewFiles>,
    settings_scroll: ScrollHandle,
    settings_drag: Rc<Cell<Option<SettingsDrag>>>,
    ignored_outputs_count: usize,
    unpaired_files: Vec<PathBuf>,
    invalid_files: Vec<PathBuf>,
    is_scanning: bool,
    is_baking: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    batch_done: usize,
    batch_total: usize,
    status_banner: String,
    temp_files: Vec<PathBuf>,
}

impl Drop for StudioApp {
    fn drop(&mut self) {
        *self.viewport.borrow_mut() = None;
        for path in self.temp_files.drain(..) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
fn window_raw_hwnd(window: &Window) -> Option<isize> {
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

fn state_file_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|dir| {
            PathBuf::from(dir)
                .join("UltraHDR Studio")
                .join("session.txt")
        })
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|dir| dir.join("ultrahdr-studio").join("session.txt"))
    }
}

struct SavedSession {
    inputs: Vec<PathBuf>,
    output_dir: Option<PathBuf>,
    config: BakeConfig,
    skip_existing: bool,
    use_gpu_bake: bool,
}

impl Default for SavedSession {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            output_dir: None,
            config: BakeConfig::default(),
            skip_existing: true,
            use_gpu_bake: false,
        }
    }
}

fn load_saved_session() -> SavedSession {
    let mut session = SavedSession::default();
    let Some(path) = state_file_path() else {
        return session;
    };
    let Ok(content) = fs::read_to_string(path) else {
        return session;
    };
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("OUT:") {
            let p = PathBuf::from(rest.trim());
            if p.is_dir() {
                session.output_dir = Some(p);
            }
        } else if let Some(rest) = line.strip_prefix("IN:") {
            let p = PathBuf::from(rest.trim());
            if p.exists() {
                session.inputs.push(p);
            }
        } else if let Some(rest) = line.strip_prefix("CFG_GAINMAP_QUALITY:") {
            if let Ok(v) = rest.trim().parse::<u8>()
                && (1..=100).contains(&v)
            {
                session.config.gainmap_quality = v;
            }
        } else if let Some(rest) = line.strip_prefix("CFG_SCALE:") {
            if let Ok(v) = rest.trim().parse::<u32>()
                && matches!(v, 1 | 2 | 4)
            {
                session.config.scale = v;
            }
        } else if let Some(rest) = line.strip_prefix("CFG_MULTICHANNEL:") {
            if let Ok(v) = rest.trim().parse::<bool>() {
                session.config.multichannel = v;
            }
        } else if let Some(rest) = line.strip_prefix("CFG_TARGET_PEAK_NITS:") {
            let trimmed = rest.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                session.config.target_peak_nits = None;
            } else if let Ok(v) = trimmed.parse::<f32>()
                && v.is_finite()
                && v > 0.0
            {
                session.config.target_peak_nits = Some(v);
            }
        } else if let Some(rest) = line.strip_prefix("CFG_SKIP_EXISTING:") {
            if let Ok(v) = rest.trim().parse::<bool>() {
                session.skip_existing = v;
            }
        } else if let Some(rest) = line.strip_prefix("CFG_USE_GPU:")
            && let Ok(v) = rest.trim().parse::<bool>()
        {
            session.use_gpu_bake = v;
        }
    }
    session
}

fn save_session(
    inputs: &[PathBuf],
    output_dir: Option<&Path>,
    config: &BakeConfig,
    skip_existing: bool,
    use_gpu_bake: bool,
) {
    let Some(path) = state_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut buf = String::new();
    if let Some(out) = output_dir {
        buf.push_str("OUT:");
        buf.push_str(&out.to_string_lossy());
        buf.push('\n');
    }
    for p in inputs {
        buf.push_str("IN:");
        buf.push_str(&p.to_string_lossy());
        buf.push('\n');
    }
    buf.push_str(&format!("CFG_GAINMAP_QUALITY:{}\n", config.gainmap_quality));
    buf.push_str(&format!("CFG_SCALE:{}\n", config.scale));
    buf.push_str(&format!("CFG_MULTICHANNEL:{}\n", config.multichannel));
    buf.push_str(&format!(
        "CFG_TARGET_PEAK_NITS:{}\n",
        config
            .target_peak_nits
            .map(|v| v.to_string())
            .unwrap_or_default()
    ));
    buf.push_str(&format!("CFG_SKIP_EXISTING:{skip_existing}\n"));
    buf.push_str(&format!("CFG_USE_GPU:{use_gpu_bake}\n"));
    let _ = fs::write(path, buf);
}

#[cfg(windows)]
fn apply_window_icon(parent_hwnd: isize) {
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, SendMessageW,
        WM_SETICON,
    };
    use windows::core::PCWSTR;

    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return;
        };
        let hwnd = HWND(parent_hwnd as *mut core::ffi::c_void);
        let hinst: windows::Win32::Foundation::HINSTANCE = HMODULE(hmodule.0).into();
        // winresource embeds the main app icon as resource ID 1 (MAKEINTRESOURCEW(1)).
        let res_id = PCWSTR::from_raw(std::ptr::without_provenance(1));
        if let Ok(big) = LoadImageW(Some(hinst), res_id, IMAGE_ICON, 48, 48, LR_SHARED) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
        }
        if let Ok(small) = LoadImageW(
            Some(hinst),
            res_id,
            IMAGE_ICON,
            16,
            16,
            LR_SHARED | LR_DEFAULTSIZE,
        ) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
    }
}

impl StudioApp {
    pub fn new(
        initial_paths: Vec<PathBuf>,
        gpu: Option<Arc<GpuContext>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let gpu_label = match &gpu {
            Some(g) => g.short_label(),
            None => "CPU · Rayon".to_string(),
        };

        let mut initial_display = DisplayHdrInfo {
            hdr_supported: false,
            hdr_enabled: false,
            bits_per_channel: 8,
            sdr_white_nits: 80.0,
            edr_headroom: None,
        };
        let viewport: ViewportSlot = Rc::new(RefCell::new(None));
        // Optional escape hatch for testing/forcing the portable SDR fallback.
        let force_sdr_fallback = std::env::var_os("ULTRAHDR_FORCE_SDR_FALLBACK").is_some();
        #[cfg(windows)]
        if !force_sdr_fallback && let Some(parent) = window_raw_hwnd(window) {
            apply_window_icon(parent);
            initial_display = query_window_display_hdr(parent);
            if let Some(g) = gpu.clone()
                && let Ok(vp) = HdrViewport::new(g, parent)
            {
                *viewport.borrow_mut() = Some(vp);
            }
        }
        #[cfg(target_os = "macos")]
        if !force_sdr_fallback && let Some(g) = gpu.clone() {
            match HdrViewport::new(g, window, cx) {
                Ok(vp) => {
                    initial_display = vp.display_info();
                    *viewport.borrow_mut() = Some(vp);
                }
                Err(err) => {
                    eprintln!("macOS EDR viewport unavailable: {err:#}");
                }
            }
        }

        let SavedSession {
            inputs: saved_inputs,
            output_dir: saved_output_dir,
            config: saved_config,
            skip_existing: saved_skip_existing,
            use_gpu_bake: saved_use_gpu_bake,
        } = load_saved_session();

        let mut app = Self {
            input_roots: Vec::new(),
            output_dir: saved_output_dir,
            config: saved_config,
            skip_existing: saved_skip_existing,
            use_gpu_bake: saved_use_gpu_bake,
            rows: Vec::new(),
            selected_index: None,
            mode: PreviewMode::Hdr,
            preview_source: PreviewSource::SourceHdr,
            split_pos: 0.5,
            dragging_split: false,
            focus_handle,
            gpu,
            gpu_label,
            viewport,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            display_info: Rc::new(Cell::new(initial_display)),
            preview_req_id: 0,
            preview_loading: false,
            preview_error: None,
            fallback_preview: None,
            settings_scroll: ScrollHandle::new(),
            settings_drag: Rc::new(Cell::new(None)),
            ignored_outputs_count: 0,
            unpaired_files: Vec::new(),
            invalid_files: Vec::new(),
            is_scanning: false,
            is_baking: false,
            cancel_flag: None,
            batch_done: 0,
            batch_total: 0,
            status_banner: "将导出的文件夹或 JPEG / PNG / JXL 拖入窗口开始工作。".into(),
            temp_files: Vec::new(),
        };

        #[cfg(target_os = "macos")]
        if app.viewport.borrow().is_some() {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let keep_going = this.update(cx, |app, cx| {
                        let info = {
                            let mut slot = app.viewport.borrow_mut();
                            let Some(vp) = slot.as_mut() else {
                                return false;
                            };
                            vp.refresh_display_info()
                        };
                        if info != app.display_info.get() {
                            app.display_info.set(info);
                            cx.notify();
                        }
                        true
                    });
                    if !matches!(keep_going, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }

        if !initial_paths.is_empty() {
            app.add_inputs(initial_paths, cx);
        } else if !saved_inputs.is_empty() {
            app.add_inputs(saved_inputs, cx);
        }
        app
    }

    fn persist_session(&self) {
        save_session(
            &self.input_roots,
            self.output_dir.as_deref(),
            &self.config,
            self.skip_existing,
            self.use_gpu_bake,
        );
    }

    fn has_selection(&self) -> bool {
        self.selected_index.is_some_and(|idx| idx < self.rows.len())
    }

    fn settings_drag_was_moved(&self) -> bool {
        self.settings_drag.get().is_some_and(|drag| drag.moved)
    }

    fn cleanup_temp_file(&mut self, path: &Path) {
        let _ = fs::remove_file(path);
        self.temp_files.retain(|p| p != path);
    }

    fn clear_preview_cache(&mut self) {
        self.fallback_preview = None;
        let files = std::mem::take(&mut self.temp_files);
        for path in files {
            let _ = fs::remove_file(path);
        }
    }

    fn clear_fallback_preview(&mut self) {
        if let Some(prev) = self.fallback_preview.take() {
            for path in [&prev.sdr_path, &prev.hdr_path, &prev.gainmap_path] {
                self.cleanup_temp_file(path);
            }
        }
    }

    fn add_inputs(&mut self, new_paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.is_baking {
            self.status_banner = "导出进行中，暂时不能添加文件。".into();
            cx.notify();
            return;
        }
        let mut added = 0usize;
        for path in new_paths {
            let norm = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !self.input_roots.iter().any(|existing| {
                existing.canonicalize().unwrap_or_else(|_| existing.clone()) == norm
            }) {
                self.input_roots.push(path);
                added += 1;
            }
        }
        if added > 0 || !self.input_roots.is_empty() {
            self.persist_session();
            self.start_scan(cx);
        }
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if self.input_roots.is_empty() {
            self.clear_all(cx);
            return;
        }
        if self.is_baking {
            return;
        }
        self.is_scanning = true;
        self.status_banner = "正在扫描文件夹并配对 HDR + SDR 图片…".into();
        let roots = self.input_roots.clone();
        let out_dir = self.output_dir.clone();
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { scan_inputs(&roots, out_dir.as_deref()) });

        cx.spawn(async move |this, cx| {
            let report = task.await;
            let _ = this.update(cx, |app, cx| {
                app.apply_scan_report(report, cx);
            });
        })
        .detach();
    }

    fn apply_scan_report(&mut self, report: ScanReport, cx: &mut Context<Self>) {
        let prev_selected_sdr = self
            .selected_index
            .and_then(|i| self.rows.get(i))
            .map(|r| r.pair.sdr.path.clone());

        self.clear_preview_cache();
        self.is_scanning = false;
        self.ignored_outputs_count = report.ignored_outputs_count;
        self.unpaired_files = report.unpaired_files;
        self.invalid_files = report.invalid_files;

        let skip = self.skip_existing;
        self.rows = report
            .pairs
            .into_iter()
            .map(|pair| {
                let is_skipped = skip && pair.already_exported;
                PairRow {
                    selected: !is_skipped,
                    status: if is_skipped {
                        RowStatus::Skipped
                    } else {
                        RowStatus::Ready
                    },
                    pair,
                }
            })
            .collect();

        self.selected_index = prev_selected_sdr
            .and_then(|p| self.rows.iter().position(|r| r.pair.sdr.path == p))
            .or_else(|| (!self.rows.is_empty()).then_some(0));

        let pending = self.rows.iter().filter(|r| r.selected).count();
        self.status_banner = format!(
            "共找到 {} 组：{} 组待导出，{} 组已跳过，忽略 {} 个旧成片。",
            self.rows.len(),
            pending,
            report.skipped_existing_count,
            self.ignored_outputs_count,
        );
        self.batch_done = 0;
        self.batch_total = 0;
        self.dragging_split = false;
        self.reset_preview_source_for_selection();
        self.request_preview_load(cx);
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        self.clear_preview_cache();
        self.input_roots.clear();
        self.rows.clear();
        self.selected_index = None;
        self.ignored_outputs_count = 0;
        self.unpaired_files.clear();
        self.invalid_files.clear();
        self.batch_done = 0;
        self.batch_total = 0;
        self.preview_req_id = self.preview_req_id.wrapping_add(1);
        self.preview_loading = false;
        self.preview_error = None;
        self.status_banner = "将导出的文件夹或 JPEG / PNG / JXL 拖入窗口开始工作。".into();
        if let Some(vp) = self.viewport.borrow_mut().as_mut() {
            vp.set_visible(false);
        }
        self.persist_session();
        cx.notify();
    }

    fn prompt_add_folder(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("选择包含 SDR JPEG 与 HDR (JPEG / PNG / JXL) 的文件夹".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |app, cx| app.add_inputs(paths, cx));
            }
        })
        .detach();
    }

    fn prompt_add_files(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择 SDR JPEG 与 HDR (JPEG / PNG / JXL) 文件".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |app, cx| app.add_inputs(paths, cx));
            }
        })
        .detach();
    }

    fn prompt_output_dir(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择输出目录".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |app, cx| {
                    app.set_output_dir(Some(dir), cx);
                });
            }
        })
        .detach();
    }

    fn set_output_dir(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        self.output_dir = dir;
        self.persist_session();
        let out_dir = self.output_dir.clone();
        let skip = self.skip_existing;
        for row in &mut self.rows {
            let new_out = compute_output_path(&row.pair.sdr.path, out_dir.as_deref());
            let exists = new_out.exists();
            row.pair.output_path = new_out;
            row.pair.already_exported = exists;
            if matches!(row.status, RowStatus::Ready | RowStatus::Skipped) {
                let is_skipped = skip && exists;
                row.status = if is_skipped {
                    RowStatus::Skipped
                } else {
                    RowStatus::Ready
                };
                row.selected = !is_skipped;
            }
        }
        let skipped = self.rows.iter().filter(|r| r.pair.already_exported).count();
        let selected = self.rows.iter().filter(|r| r.selected).count();
        self.status_banner = match &self.output_dir {
            Some(d) => format!(
                "输出目录：{}（已有 {} 个成片，已选 {} 组）。",
                d.display(),
                skipped,
                selected
            ),
            None => format!(
                "输出目录已重置为与 SDR 原图同目录（已有 {} 个成片，已选 {} 组）。",
                skipped, selected
            ),
        };
        self.reset_preview_source_for_selection();
        self.request_preview_load(cx);
        cx.notify();
    }

    fn set_skip_existing(&mut self, skip: bool, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        self.skip_existing = skip;
        self.persist_session();
        for row in &mut self.rows {
            if matches!(row.status, RowStatus::Ready | RowStatus::Skipped)
                && row.pair.already_exported
            {
                if skip {
                    row.status = RowStatus::Skipped;
                    row.selected = false;
                } else {
                    row.status = RowStatus::Ready;
                    row.selected = true;
                }
            }
        }
        let selected = self.rows.iter().filter(|r| r.selected).count();
        self.status_banner = if skip {
            format!("已开启跳过已导出文件 — 已选 {selected} 组。")
        } else {
            format!("已关闭跳过已导出文件 — 已选 {selected} 组（将覆盖已有成片）。")
        };
        cx.notify();
    }

    fn select_pending(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        for row in &mut self.rows {
            row.selected = !row.pair.already_exported;
            Self::refresh_row_status(row);
        }
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        for row in &mut self.rows {
            row.selected = true;
            Self::refresh_row_status(row);
        }
        cx.notify();
    }

    fn select_none(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            return;
        }
        for row in &mut self.rows {
            row.selected = false;
            Self::refresh_row_status(row);
        }
        cx.notify();
    }

    fn refresh_row_status(row: &mut PairRow) {
        if matches!(row.status, RowStatus::Ready | RowStatus::Skipped) {
            row.status = if row.pair.already_exported && !row.selected {
                RowStatus::Skipped
            } else {
                RowStatus::Ready
            };
        }
    }

    fn reset_preview_source_for_selection(&mut self) {
        let output_exists = self
            .selected_index
            .and_then(|idx| self.rows.get(idx))
            .is_some_and(|row| row.pair.output_path.exists());
        self.preview_source = if output_exists {
            PreviewSource::Output
        } else {
            PreviewSource::SourceHdr
        };
    }

    fn select_row(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.rows.len() {
            return;
        }
        if self.selected_index != Some(idx) {
            self.selected_index = Some(idx);
            self.dragging_split = false;
            self.reset_preview_source_for_selection();
            self.request_preview_load(cx);
        }
        cx.notify();
    }

    fn request_preview_load(&mut self, cx: &mut Context<Self>) {
        self.preview_req_id = self.preview_req_id.wrapping_add(1);
        let req_id = self.preview_req_id;
        self.clear_fallback_preview();
        let Some(idx) = self.selected_index.filter(|&i| i < self.rows.len()) else {
            self.preview_loading = false;
            self.preview_error = None;
            return;
        };
        let row = &self.rows[idx];
        let output_exists = row.pair.output_path.exists();
        if self.preview_source == PreviewSource::Output && !output_exists {
            self.preview_source = PreviewSource::SourceHdr;
        }
        let (sdr_path, uhdr_path) = if self.preview_source == PreviewSource::Output {
            (row.pair.sdr.path.clone(), row.pair.output_path.clone())
        } else {
            (row.pair.sdr.path.clone(), row.pair.hdr.path.clone())
        };

        let has_viewport = self.viewport.borrow().is_some();
        self.preview_loading = true;
        self.preview_error = None;
        let task = cx.background_executor().spawn(async move {
            let decoded = decode_preview_pair(&sdr_path, &uhdr_path)?;
            if has_viewport {
                Ok::<_, anyhow::Error>(PreviewLoadResult::Native(decoded))
            } else {
                Ok(PreviewLoadResult::Fallback(write_fallback_preview(
                    &decoded,
                )?))
            }
        });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(PreviewLoadResult::Native(decoded)) => {
                        if app.preview_req_id != req_id {
                            return;
                        }
                        app.preview_loading = false;
                        app.preview_error = None;
                        if let Some(vp) = app.viewport.borrow_mut().as_mut() {
                            vp.upload_preview(&decoded);
                        }
                    }
                    Ok(PreviewLoadResult::Fallback(files)) => {
                        if app.preview_req_id != req_id {
                            for path in [&files.sdr_path, &files.hdr_path, &files.gainmap_path] {
                                let _ = fs::remove_file(path);
                            }
                            return;
                        }
                        app.preview_loading = false;
                        app.preview_error = None;
                        app.temp_files.push(files.sdr_path.clone());
                        app.temp_files.push(files.hdr_path.clone());
                        app.temp_files.push(files.gainmap_path.clone());
                        app.fallback_preview = Some(files);
                    }
                    Err(err) => {
                        if app.preview_req_id != req_id {
                            return;
                        }
                        app.preview_loading = false;
                        app.preview_error = Some(format!("{err:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_or_cancel_bake(&mut self, cx: &mut Context<Self>) {
        if self.is_baking {
            if let Some(flag) = &self.cancel_flag {
                flag.store(true, Ordering::Relaxed);
                self.status_banner = "正在取消，当前图片完成后停止…".into();
                cx.notify();
            }
            return;
        }

        let jobs: Vec<(usize, PathBuf, PathBuf, PathBuf)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selected)
            .map(|(i, r)| {
                (
                    i,
                    r.pair.sdr.path.clone(),
                    r.pair.hdr.path.clone(),
                    r.pair.output_path.clone(),
                )
            })
            .collect();

        if jobs.is_empty() || self.is_scanning {
            return;
        }

        let cfg = self.config;
        let gpu = if self.use_gpu_bake {
            self.gpu.clone()
        } else {
            None
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_baking = true;
        self.batch_done = 0;
        self.batch_total = jobs.len();
        for &(idx, _, _, _) in &jobs {
            if let Some(row) = self.rows.get_mut(idx) {
                row.status = RowStatus::Queued;
            }
        }
        self.status_banner = format!("正在导出 {} 组…", jobs.len());
        cx.notify();

        let (tx, rx) = mpsc::channel::<BatchEvent>();
        std::thread::spawn(move || {
            let mut cancelled = false;
            for (idx, sdr, hdr, out) in jobs {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                let _ = tx.send(BatchEvent::Started(idx));
                match bake_pair_with_gpu(&sdr, &hdr, &out, &cfg, gpu.as_deref()) {
                    Ok(outcome) => {
                        let _ = tx.send(BatchEvent::Done(idx, outcome));
                    }
                    Err(err) => {
                        let _ = tx.send(BatchEvent::Failed(idx, format!("{err:#}")));
                    }
                }
            }
            let _ = tx.send(BatchEvent::Finished { cancelled });
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut finished = false;
                let mut batch = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(ev) => {
                            if matches!(ev, BatchEvent::Finished { .. }) {
                                finished = true;
                            }
                            batch.push(ev);
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            finished = true;
                            break;
                        }
                    }
                }

                if !batch.is_empty() {
                    let ok = this.update(cx, |app, cx| {
                        for ev in batch {
                            app.handle_batch_event(ev, cx);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }

                if finished {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        })
        .detach();
    }

    fn handle_batch_event(&mut self, ev: BatchEvent, cx: &mut Context<Self>) {
        match ev {
            BatchEvent::Started(idx) => {
                if let Some(row) = self.rows.get_mut(idx) {
                    row.status = RowStatus::Baking;
                    self.status_banner = format!(
                        "正在导出（{}/{}）：{}",
                        self.batch_done + 1,
                        self.batch_total,
                        file_name(&row.pair.sdr.path)
                    );
                }
            }
            BatchEvent::Done(idx, outcome) => {
                self.batch_done += 1;
                if let Some(row) = self.rows.get_mut(idx) {
                    row.pair.already_exported = true;
                    row.selected = false;
                    row.status = RowStatus::Done(outcome);
                }
                if self.selected_index == Some(idx) {
                    self.preview_source = PreviewSource::Output;
                    self.request_preview_load(cx);
                }
            }
            BatchEvent::Failed(idx, err) => {
                self.batch_done += 1;
                if let Some(row) = self.rows.get_mut(idx) {
                    row.status = RowStatus::Failed(err);
                }
            }
            BatchEvent::Finished { cancelled } => {
                self.is_baking = false;
                self.cancel_flag = None;
                for row in &mut self.rows {
                    if matches!(row.status, RowStatus::Queued) {
                        row.status = if self.skip_existing && row.pair.already_exported {
                            RowStatus::Skipped
                        } else {
                            RowStatus::Ready
                        };
                    }
                }
                let ok_count = self
                    .rows
                    .iter()
                    .filter(|r| matches!(r.status, RowStatus::Done(_)))
                    .count();
                let fail_count = self
                    .rows
                    .iter()
                    .filter(|r| matches!(r.status, RowStatus::Failed(_)))
                    .count();
                self.status_banner = if cancelled {
                    format!(
                        "已取消 — 已处理 {}/{}（成功 {}，失败 {}）。",
                        self.batch_done, self.batch_total, ok_count, fail_count
                    )
                } else {
                    format!("导出完成 — 成功 {ok_count} 组，失败 {fail_count} 组。")
                };
            }
        }
    }

    fn update_split_from_mouse(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = self.viewport_bounds.get();
        let width = bounds.size.width.as_f32();
        if width <= 1.0 {
            return;
        }
        let x = (position.x - bounds.origin.x).as_f32() / width;
        self.split_pos = x.clamp(0.0, 1.0);
        cx.notify();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if ev.keystroke.modifiers.modified() {
            return;
        }
        let key = ev.keystroke.key.to_ascii_lowercase();
        match key.as_str() {
            "space" => {
                if self.has_selection() {
                    self.mode = if self.mode == PreviewMode::Hdr {
                        PreviewMode::Sdr
                    } else {
                        PreviewMode::Hdr
                    };
                    cx.notify();
                }
            }
            "h" => {
                self.mode = PreviewMode::Hdr;
                cx.notify();
            }
            "s" => {
                self.mode = PreviewMode::Sdr;
                cx.notify();
            }
            "c" => {
                self.mode = PreviewMode::Split;
                cx.notify();
            }
            "g" => {
                self.mode = PreviewMode::GainMap;
                cx.notify();
            }
            "up" if !self.rows.is_empty() => {
                let idx = self
                    .selected_index
                    .map(|i| if i == 0 { self.rows.len() - 1 } else { i - 1 })
                    .unwrap_or(0);
                self.select_row(idx, cx);
            }
            "down" if !self.rows.is_empty() => {
                let idx = self
                    .selected_index
                    .map(|i| (i + 1) % self.rows.len())
                    .unwrap_or(0);
                self.select_row(idx, cx);
            }
            _ => {}
        }
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected_count = self.rows.iter().filter(|r| r.selected).count();
        let is_baking = self.is_baking;
        let is_scanning = self.is_scanning;
        let info = self.display_info.get();
        let gpu_label = self.gpu_label.clone();

        let engine_badge = icon_badge(LucideIcon::Cpu, gpu_label, rgb(0x93C5FD), rgb(0x172033));
        let display_badge = match info.edr_headroom {
            Some(headroom) if headroom > 1.001 => icon_badge(
                LucideIcon::Sun,
                format!("HDR EDR {:.2}×", headroom),
                rgb(COL_AMBER),
                rgb(0x2B200B),
            ),
            Some(_) => icon_badge(
                LucideIcon::Sun,
                "EDR 无余量 (1.00×)",
                rgb(COL_MUTED),
                rgb(COL_CARD),
            ),
            None if info.hdr_enabled => icon_badge(
                LucideIcon::Sun,
                format!(
                    "HDR {}-bit 实景 · 白点 {:.0} nit",
                    info.bits_per_channel, info.sdr_white_nits
                ),
                rgb(COL_AMBER),
                rgb(0x2B200B),
            ),
            None => icon_badge(LucideIcon::Sun, "SDR 显示器", rgb(COL_MUTED), rgb(COL_CARD)),
        };

        let has_roots = !self.input_roots.is_empty();

        div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(COL_SIDEBAR))
            .border_b_1()
            .border_color(rgb(COL_BORDER))
            .child(
                TitleBar::new().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_2()
                        .child(
                            Icon::new(LucideIcon::Sparkles)
                                .size(px(14.))
                                .text_color(rgb(COL_AMBER)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(COL_TEXT))
                                .child("UltraHDR 暗房"),
                        )
                        .child(engine_badge)
                        .child(display_badge),
                ),
            )
            .child(
                div()
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(action_button_with_icon(
                                "open-folder",
                                Some(LucideIcon::FolderOpen),
                                "打开文件夹",
                                BtnKind::Outline,
                                is_baking,
                                cx.listener(|this, _, _, cx| this.prompt_add_folder(cx)),
                            ))
                            .child(action_button_with_icon(
                                "add-files",
                                Some(LucideIcon::Image),
                                "添加图片",
                                BtnKind::Outline,
                                is_baking,
                                cx.listener(|this, _, _, cx| this.prompt_add_files(cx)),
                            ))
                            .child(action_button_with_icon(
                                "rescan",
                                Some(LucideIcon::RefreshCw),
                                "重新扫描",
                                BtnKind::Ghost,
                                is_baking || is_scanning || !has_roots,
                                cx.listener(|this, _, _, cx| this.start_scan(cx)),
                            )),
                    )
                    .child(if is_baking {
                        action_button_with_icon(
                            "bake-action",
                            Some(LucideIcon::Square),
                            "停止导出",
                            BtnKind::Danger,
                            false,
                            cx.listener(|this, _, _, cx| this.start_or_cancel_bake(cx)),
                        )
                    } else {
                        action_button_with_icon(
                            "bake-action",
                            Some(LucideIcon::Play),
                            format!("开始导出 ({selected_count})"),
                            BtnKind::Primary,
                            selected_count == 0 || is_scanning,
                            cx.listener(|this, _, _, cx| this.start_or_cancel_bake(cx)),
                        )
                    }),
            )
    }

    fn render_left_pane(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let total = self.rows.len();
        let pending = self.rows.iter().filter(|r| r.selected).count();
        let skipped = self
            .rows
            .iter()
            .filter(|r| matches!(r.status, RowStatus::Skipped))
            .count();
        let ignored = self.ignored_outputs_count;
        let unpaired = self.unpaired_files.len();
        let invalid = self.invalid_files.len();
        let show_progress = self.batch_total > 0;
        let progress_pct = if self.batch_total > 0 {
            (self.batch_done as f32 / self.batch_total as f32) * 100.0
        } else {
            0.0
        };
        let is_baking = self.is_baking;
        let has_rows = !self.rows.is_empty();
        let selected_index = self.selected_index;

        let mut hint = format!("共 {total} 组 · 待导出 {pending} · 已跳过 {skipped}");
        if ignored > 0 || unpaired > 0 || invalid > 0 {
            hint.push_str(&format!(
                " · 忽略 {ignored} / 未配对 {unpaired} / 无效 {invalid}"
            ));
        }

        let mut list_content = div().flex().flex_col().gap_1p5().p_3();
        if self.rows.is_empty() {
            list_content = list_content.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .py_16()
                    .px_6()
                    .rounded_md()
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(COL_BORDER))
                    .bg(rgb(COL_SIDEBAR))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(COL_TEXT))
                            .child(if self.is_scanning {
                                "正在扫描图片…"
                            } else {
                                "将导出的文件夹或 JPEG / PNG / JXL 拖到此处"
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_MUTED))
                            .child("自动配对 SDR JPEG 与 HDR（GainMap JPEG / 16-bit PNG / JXL）：优先 XMP OriginalDocumentID，其次文件名；自动跳过已有的 *-merge.jpg / *-motion.jpg。"),
                    ),
            );
        } else {
            for (idx, row) in self.rows.iter().enumerate() {
                let is_selected_row = selected_index == Some(idx);
                let sdr_name = file_name(&row.pair.sdr.path);
                let gamut = row
                    .pair
                    .sdr
                    .gamut()
                    .map(|g| g.short_label())
                    .unwrap_or("Unknown");
                let peak = row.pair.hdr.target_peak_nits();
                let hdr_fmt_badge = row.pair.hdr.hdr_source_meta().map(|_| {
                    badge(
                        row.pair.hdr.hdr_format_label(),
                        rgb(0xFCD34D),
                        rgb(0x2B200B),
                    )
                });
                let match_badge = if row.pair.matched_by_doc_id {
                    badge("DocID", rgb(0x93C5FD), rgb(0x172542))
                } else {
                    badge("文件名", rgb(0xFCD34D), rgb(0x2E230B))
                };
                let (status_label, status_fg, status_bg) = match &row.status {
                    RowStatus::Ready => {
                        if row.pair.already_exported {
                            ("强制覆盖".to_string(), rgb(COL_AMBER), rgb(0x2E230B))
                        } else {
                            ("待导出".to_string(), rgb(0x93C5FD), rgb(0x172542))
                        }
                    }
                    RowStatus::Skipped => ("已跳过".to_string(), rgb(COL_MUTED), rgb(COL_WELL)),
                    RowStatus::Queued => ("排队中".to_string(), rgb(0x93C5FD), rgb(0x172542)),
                    RowStatus::Baking => ("导出中…".to_string(), rgb(COL_AMBER), rgb(0x2E230B)),
                    RowStatus::Done(outcome) => (
                        format!("{:.0} ms", outcome.elapsed_ms),
                        rgb(COL_GREEN),
                        rgb(0x0D2820),
                    ),
                    RowStatus::Failed(_) => ("失败".to_string(), rgb(COL_RED), rgb(0x331416)),
                };

                let row_el = div()
                    .id(("pair-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(if is_selected_row {
                        rgb(COL_BORDER_STRONG)
                    } else {
                        rgb(COL_BORDER)
                    })
                    .bg(if is_selected_row {
                        rgb(COL_HOVER)
                    } else {
                        rgb(COL_CARD)
                    })
                    .hover(move |style| style.bg(rgb(COL_HOVER)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_row(idx, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(div().flex_none().w(px(2.5)).h(px(28.)).rounded_full().bg(
                                if is_selected_row {
                                    rgb(COL_AMBER)
                                } else if matches!(row.status, RowStatus::Done(_)) {
                                    rgb(COL_GREEN)
                                } else {
                                    rgb(COL_CARD)
                                },
                            ))
                            .child(
                                Checkbox::new(("row-check", idx))
                                    .checked(row.selected)
                                    .disabled(is_baking)
                                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(r) = this.rows.get_mut(idx) {
                                            r.selected = *checked;
                                            Self::refresh_row_status(r);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(COL_TEXT))
                                                    .truncate()
                                                    .child(sdr_name),
                                            )
                                            .child(match_badge)
                                            .when_some(hdr_fmt_badge, |this, b| this.child(b)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(COL_MUTED))
                                            .whitespace_nowrap()
                                            .truncate()
                                            .child(format!(
                                                "{}×{} · {} · {:.0} nit",
                                                row.pair.sdr.width(),
                                                row.pair.sdr.height(),
                                                gamut,
                                                peak,
                                            )),
                                    ),
                            ),
                    )
                    .child(badge(status_label, status_fg, status_bg));

                list_content = list_content.child(row_el);
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(320.))
            .h_full()
            .bg(rgb(COL_SIDEBAR))
            .border_r_1()
            .border_color(rgb(COL_BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(COL_BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(COL_TEXT))
                                    .child("照片队列"),
                            )
                            .child(badge(
                                format!("{total} 组"),
                                rgb(COL_SECONDARY),
                                rgb(COL_CARD),
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_MUTED))
                            .child(if total > 0 {
                                hint
                            } else {
                                self.status_banner.clone()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(action_button(
                                "sel-pending",
                                "仅选未导出",
                                BtnKind::Ghost,
                                is_baking || !has_rows,
                                cx.listener(|this, _, _, cx| this.select_pending(cx)),
                            ))
                            .child(action_button(
                                "sel-all",
                                "全选",
                                BtnKind::Ghost,
                                is_baking || !has_rows,
                                cx.listener(|this, _, _, cx| this.select_all(cx)),
                            ))
                            .child(action_button(
                                "sel-none",
                                "全不选",
                                BtnKind::Ghost,
                                is_baking || !has_rows,
                                cx.listener(|this, _, _, cx| this.select_none(cx)),
                            ))
                            .child(action_button(
                                "clear-all",
                                "清空",
                                BtnKind::Ghost,
                                is_baking || (!has_rows && self.input_roots.is_empty()),
                                cx.listener(|this, _, _, cx| this.clear_all(cx)),
                            )),
                    )
                    .when(show_progress, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Progress::new("batch-progress").value(progress_pct)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(COL_MUTED))
                                        .child(format!("{}/{}", self.batch_done, self.batch_total)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("pair-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list_content),
            )
    }

    fn render_fallback_preview(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.mode;
        let split_pos = self.split_pos.clamp(0.0, 1.0);
        let preview = self.fallback_preview.clone();
        let preview_error = self.preview_error.clone();
        let preview_loading = self.preview_loading;
        let bounds_cell = self.viewport_bounds.clone();
        let bounds = bounds_cell.get();
        let stage_w = bounds.size.width.as_f32().max(0.0);
        let stage_h = bounds.size.height.as_f32().max(0.0);
        let split_x = stage_w * split_pos;

        let content: AnyElement = if let Some(files) = preview {
            match mode {
                PreviewMode::Hdr => img(files.hdr_path)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                PreviewMode::Sdr => img(files.sdr_path)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                PreviewMode::GainMap => img(files.gainmap_path)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                PreviewMode::Split => div()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(
                        img(files.hdr_path)
                            .absolute()
                            .left_0()
                            .top_0()
                            .w(px(stage_w))
                            .h(px(stage_h))
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .w(px(split_x))
                            .h(px(stage_h))
                            .overflow_hidden()
                            .child(
                                img(files.sdr_path)
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .w(px(stage_w))
                                    .h(px(stage_h))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px((split_x - 1.0).max(0.0)))
                            .top_0()
                            .w(px(2.0))
                            .h(px(stage_h))
                            .bg(rgb(0xF3F4F6)),
                    )
                    .into_any_element(),
            }
        } else if let Some(err) = preview_error {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_8()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(COL_RED))
                        .child(format!("预览生成失败：{err}")),
                )
                .into_any_element()
        } else if preview_loading {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(COL_MUTED))
                        .child("正在解码并生成预览…"),
                )
                .into_any_element()
        } else {
            div().size_full().into_any_element()
        };

        let probe_bounds = bounds_cell;
        let probe = canvas(
            move |bounds, window, _cx| {
                if probe_bounds.get() != bounds {
                    probe_bounds.set(bounds);
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .left_0()
        .top_0()
        .size_full();

        div()
            .size_full()
            .p_2()
            .child(
                div()
                    .id("fallback-preview-stage")
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(probe)
                    .child(content)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            if this.mode == PreviewMode::Split && this.has_selection() {
                                this.dragging_split = true;
                                this.update_split_from_mouse(ev.position, cx);
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                        if this.dragging_split {
                            if ev.dragging() {
                                this.update_split_from_mouse(ev.position, cx);
                            } else {
                                this.dragging_split = false;
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _ev: &MouseUpEvent, _window, cx| {
                            if this.dragging_split {
                                this.dragging_split = false;
                                cx.notify();
                            }
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_center_pane(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let has_selection = self.has_selection();
        let selected_index = self.selected_index;
        let output_exists = selected_index
            .and_then(|idx| self.rows.get(idx))
            .is_some_and(|row| row.pair.output_path.exists());

        // Keep the child HWND hidden when no image is selected.
        if !has_selection && let Some(vp) = self.viewport.borrow_mut().as_mut() {
            vp.set_visible(false);
        }

        let mode = self.mode;
        let split_pos = self.split_pos;
        let output_source = self.preview_source == PreviewSource::Output;

        let mode_button = |icon: LucideIcon,
                           label: &'static str,
                           id: &'static str,
                           target: PreviewMode,
                           amber: bool| {
            seg_button(
                id,
                Some(icon),
                label,
                mode == target,
                amber,
                !has_selection,
                cx.listener(move |this, _, _, cx| {
                    this.mode = target;
                    this.dragging_split = false;
                    cx.notify();
                }),
            )
        };

        let source_controls: AnyElement = if output_exists {
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .p(px(2.))
                .rounded_lg()
                .border_1()
                .border_color(rgb(COL_BORDER))
                .bg(rgb(COL_WELL))
                .child(seg_button(
                    "source-output",
                    None,
                    "已导出成片",
                    output_source,
                    false,
                    !has_selection,
                    cx.listener(|this, _, _, cx| {
                        if this.preview_source != PreviewSource::Output {
                            this.preview_source = PreviewSource::Output;
                            this.request_preview_load(cx);
                        }
                        cx.notify();
                    }),
                ))
                .child(seg_button(
                    "source-hdr",
                    None,
                    "源 HDR",
                    !output_source,
                    false,
                    !has_selection,
                    cx.listener(|this, _, _, cx| {
                        if this.preview_source != PreviewSource::SourceHdr {
                            this.preview_source = PreviewSource::SourceHdr;
                            this.request_preview_load(cx);
                        }
                        cx.notify();
                    }),
                ))
                .into_any_element()
        } else {
            div()
                .px(px(8.))
                .text_xs()
                .text_color(rgb(COL_MUTED))
                .child("实时预览（源 HDR）")
                .into_any_element()
        };

        let control_bar = div()
            .flex_none()
            .h(px(46.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .bg(rgb(COL_SIDEBAR))
            .border_b_1()
            .border_color(rgb(COL_BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .p(px(2.))
                            .rounded_lg()
                            .border_1()
                            .border_color(rgb(COL_BORDER))
                            .bg(rgb(COL_WELL))
                            .child(mode_button(
                                LucideIcon::Sun,
                                "HDR",
                                "mode-hdr",
                                PreviewMode::Hdr,
                                true,
                            ))
                            .child(mode_button(
                                LucideIcon::Contrast,
                                "SDR",
                                "mode-sdr",
                                PreviewMode::Sdr,
                                false,
                            ))
                            .child(mode_button(
                                LucideIcon::Columns2,
                                "分屏对比",
                                "mode-split",
                                PreviewMode::Split,
                                false,
                            ))
                            .child(mode_button(
                                LucideIcon::Layers,
                                "增益图",
                                "mode-gainmap",
                                PreviewMode::GainMap,
                                false,
                            )),
                    )
                    .child(source_controls),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(COL_MUTED))
                    .child("空格 秒切 HDR/SDR"),
            );

        let has_viewport = self.viewport.borrow().is_some();
        let viewport_slot = self.viewport.clone();
        let viewport_bounds = self.viewport_bounds.clone();
        let display_info = self.display_info.clone();
        let focus_handle = self.focus_handle.clone();

        let viewport_content: AnyElement = if !has_selection {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .px_8()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(COL_TEXT))
                                .child(if self.is_scanning {
                                    "正在扫描图片…"
                                } else {
                                    "将导出的文件夹或 JPEG / PNG / JXL 拖到此处"
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(COL_MUTED))
                                .child("自动识别 SDR + HDR 配对并实时呈现真 HDR 暗房预览"),
                        ),
                )
                .child(action_button(
                    "empty-open-folder",
                    "选择文件夹",
                    BtnKind::Primary,
                    self.is_baking,
                    cx.listener(|this, _, _, cx| this.prompt_add_folder(cx)),
                ))
                .into_any_element()
        } else if has_viewport {
            let slot_for_paint = viewport_slot.clone();
            let bounds_for_paint = viewport_bounds.clone();
            let display_for_paint = display_info.clone();
            let canvas_el = canvas(
                move |bounds, _window, _cx| {
                    bounds_for_paint.set(bounds);
                },
                move |bounds, _prepaint, window, _cx| {
                    let scale = window.scale_factor();
                    let x = (bounds.origin.x.as_f32() * scale).round() as i32;
                    let y = (bounds.origin.y.as_f32() * scale).round() as i32;
                    let w = (bounds.size.width.as_f32() * scale).round().max(1.0) as u32;
                    let h = (bounds.size.height.as_f32() * scale).round().max(1.0) as u32;
                    if let Some(vp) = slot_for_paint.borrow_mut().as_mut() {
                        let info = vp.sync_bounds(x, y, w, h);
                        if info != display_for_paint.get() {
                            display_for_paint.set(info);
                            window.refresh();
                        }
                        vp.set_visible(true);
                        vp.render(mode, split_pos);
                    }
                },
            )
            .size_full();

            let mut viewport_el = div()
                .id("darkroom-viewport")
                .size_full()
                .relative()
                .overflow_hidden()
                .bg(rgb(COL_CANVAS))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        if this.mode == PreviewMode::Split && this.has_selection() {
                            this.dragging_split = true;
                            this.update_split_from_mouse(ev.position, cx);
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                    if this.dragging_split {
                        if ev.dragging() {
                            this.update_split_from_mouse(ev.position, cx);
                        } else {
                            this.dragging_split = false;
                            cx.notify();
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _ev: &MouseUpEvent, _window, cx| {
                        if this.dragging_split {
                            this.dragging_split = false;
                            cx.notify();
                        }
                    }),
                );
            #[cfg(target_os = "macos")]
            {
                let native_view = self.viewport.borrow().as_ref().map(|vp| vp.native_view());
                if let Some(native_view) = native_view {
                    viewport_el = viewport_el
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .size_full()
                                .child(native_view),
                        )
                        .child(canvas_el.absolute().left_0().top_0().size_full())
                        // NativeView blocks mouse input behind it; this
                        // transparent GPUI layer keeps split dragging on GPUI.
                        .child(
                            div()
                                .id("darkroom-viewport-input")
                                .absolute()
                                .left_0()
                                .top_0()
                                .size_full()
                                .occlude(),
                        );
                } else {
                    viewport_el = viewport_el.child(canvas_el);
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                viewport_el = viewport_el.child(canvas_el);
            }
            viewport_el.into_any_element()
        } else {
            self.render_fallback_preview(cx)
        };

        let info = self.display_info.get();
        let surface_is_hdr = self
            .viewport
            .borrow()
            .as_ref()
            .is_some_and(|vp| vp.is_hdr_surface());
        let mode_text = if !has_selection {
            "等待选择照片".to_string()
        } else {
            match self.mode {
                PreviewMode::Hdr => {
                    if !has_viewport {
                        "SDR 色调映射预览".to_string()
                    } else if surface_is_hdr {
                        match info.edr_headroom {
                            Some(headroom) if headroom > 1.001 => {
                                format!("EDR 16-bit 浮点真 HDR · {:.2}× 余量", headroom)
                            }
                            Some(_) => "EDR 无余量 · SDR 映射预览".to_string(),
                            None if info.hdr_enabled => "scRGB 16-bit 浮点真 HDR".to_string(),
                            None => "SDR 基准预览".to_string(),
                        }
                    } else {
                        "SDR 基准预览".to_string()
                    }
                }
                PreviewMode::Sdr => "SDR 基准预览".to_string(),
                PreviewMode::Split => {
                    format!("分屏 {:.0}% · 拖动对比", self.split_pos * 100.0)
                }
                PreviewMode::GainMap => "GainMap 增益图".to_string(),
            }
        };

        let info_left = if let Some(idx) = selected_index.filter(|&i| i < self.rows.len()) {
            let row = &self.rows[idx];
            let gamut = row
                .pair
                .sdr
                .gamut()
                .map(|g| g.short_label())
                .unwrap_or("Unknown");
            let subsampling = row
                .pair
                .sdr
                .jpeg_summary()
                .map(|s| s.subsampling.as_str())
                .unwrap_or("?");
            let peak = row.pair.hdr.target_peak_nits();
            let hdr_fmt = row.pair.hdr.hdr_format_label();
            format!(
                "{} · {}×{} · {} · {} · {} · 峰值 {:.0} nit",
                file_name(&row.pair.sdr.path),
                row.pair.sdr.width(),
                row.pair.sdr.height(),
                gamut,
                subsampling,
                hdr_fmt,
                peak,
            )
        } else {
            self.status_banner.clone()
        };

        // Keep the focus handle referenced so clippy does not flag the clone.
        let _ = focus_handle;

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(COL_CANVAS))
            .child(control_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(viewport_content),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .bg(rgb(COL_SIDEBAR))
                    .border_t_1()
                    .border_color(rgb(COL_BORDER))
                    .text_xs()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(COL_SECONDARY))
                            .child(info_left),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(if surface_is_hdr && info.hdr_enabled {
                                rgb(COL_AMBER)
                            } else {
                                rgb(COL_MUTED)
                            })
                            .child(mode_text),
                    ),
            )
    }

    fn render_right_pane(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_baking = self.is_baking;
        let cfg = self.config;
        let skip_existing = self.skip_existing;
        let has_custom_out = self.output_dir.is_some();
        let settings_scroll = self.settings_scroll.clone();
        let scroll_for_down = settings_scroll.clone();
        let scroll_for_move = settings_scroll.clone();
        let drag_for_down = self.settings_drag.clone();
        let drag_for_move = self.settings_drag.clone();
        let drag_for_up = self.settings_drag.clone();

        let presets_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_title("预设方案"))
            .child({
                let mut cards = div().flex().flex_col().gap_1p5();
                for preset in PRESETS {
                    let active = cfg == preset.config;
                    let mut card = div()
                        .id(preset.id)
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(if active {
                            rgb(COL_BORDER_STRONG)
                        } else {
                            rgb(COL_BORDER)
                        })
                        .bg(if active {
                            rgb(COL_ACTIVE)
                        } else {
                            rgb(COL_CARD)
                        })
                        .when(!is_baking, |this| {
                            this.cursor_pointer()
                                .hover(move |style| style.bg(rgb(COL_HOVER)))
                        })
                        .when(is_baking, |this| this.opacity(0.55))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(COL_TEXT))
                                        .child(preset.title),
                                )
                                .when(active, |this| {
                                    this.child(badge("当前", rgb(COL_AMBER), rgb(0x2E230B)))
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(COL_MUTED))
                                .child(preset.desc),
                        );
                    if !is_baking {
                        card = card.on_click(cx.listener(move |this, _, _, cx| {
                            if this.settings_drag_was_moved() {
                                return;
                            }
                            this.config = preset.config;
                            this.persist_session();
                            cx.notify();
                        }));
                    }
                    cards = cards.child(card);
                }
                cards
            });

        let mut scale_row = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p(px(2.))
            .rounded_lg()
            .border_1()
            .border_color(rgb(COL_BORDER))
            .bg(rgb(COL_WELL));
        for scale in [1u32, 2, 4] {
            scale_row = scale_row.child(param_seg_item(
                ("scale", scale as usize),
                format!("{scale}×"),
                cfg.scale == scale,
                is_baking,
                cx.listener(move |this, _, _, cx| {
                    if this.settings_drag_was_moved() {
                        return;
                    }
                    this.config.scale = scale;
                    this.persist_session();
                    cx.notify();
                }),
            ));
        }
        let mut quality_row = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p(px(2.))
            .rounded_lg()
            .border_1()
            .border_color(rgb(COL_BORDER))
            .bg(rgb(COL_WELL));
        for q in [80u8, 85, 90, 95, 100] {
            quality_row = quality_row.child(param_seg_item(
                ("quality", usize::from(q)),
                format!("{q}"),
                cfg.gainmap_quality == q,
                is_baking,
                cx.listener(move |this, _, _, cx| {
                    if this.settings_drag_was_moved() {
                        return;
                    }
                    this.config.gainmap_quality = q;
                    this.persist_session();
                    cx.notify();
                }),
            ));
        }

        let mut peak_row = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p(px(2.))
            .rounded_lg()
            .border_1()
            .border_color(rgb(COL_BORDER))
            .bg(rgb(COL_WELL));
        for (idx, (label, peak_opt)) in [
            ("自动", None),
            ("1000", Some(1000.0f32)),
            ("1600", Some(1600.0f32)),
            ("2000", Some(2000.0f32)),
            ("4000", Some(4000.0f32)),
        ]
        .into_iter()
        .enumerate()
        {
            let active = match (cfg.target_peak_nits, peak_opt) {
                (None, None) => true,
                (Some(a), Some(b)) => (a - b).abs() < 1.0,
                _ => false,
            };
            peak_row = peak_row.child(param_seg_item(
                ("peak", idx),
                label,
                active,
                is_baking,
                cx.listener(move |this, _, _, cx| {
                    if this.settings_drag_was_moved() {
                        return;
                    }
                    this.config.target_peak_nits = peak_opt;
                    this.persist_session();
                    cx.notify();
                }),
            ));
        }

        let selected_idx = self.selected_index.filter(|&i| i < self.rows.len());
        let selected_count = self.rows.iter().filter(|r| r.selected).count();
        let batch_est_total: usize = self
            .rows
            .iter()
            .filter(|r| r.selected)
            .filter_map(|r| r.pair.sdr.jpeg_summary())
            .map(|s| estimate_output_bytes(s, &cfg).0)
            .sum();

        let estimate_card: AnyElement = if let Some(idx) = selected_idx
            && let Some(sdr_sum) = self.rows[idx].pair.sdr.jpeg_summary()
        {
            let (est_total, est_gm) = estimate_output_bytes(sdr_sum, &cfg);
            let delta_pct = if sdr_sum.primary_size > 0 {
                (est_gm as f64 / sdr_sum.primary_size as f64) * 100.0
            } else {
                0.0
            };
            let gm_share = if est_total > 0 {
                ((est_gm as f32 / est_total as f32) * 100.0).clamp(4.0, 96.0)
            } else {
                15.0
            };
            let base_share = 100.0 - gm_share;
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(rgb(COL_BORDER))
                .bg(rgb(COL_CARD))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(section_title("预估输出体积"))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(COL_TEXT))
                                .child(format!("约 {}", fmt_bytes(est_total))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .w_full()
                        .h(px(5.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(rgb(COL_WELL))
                        .child(
                            div()
                                .h_full()
                                .w(relative(base_share / 100.0))
                                .bg(rgb(0x475569)),
                        )
                        .child(
                            div()
                                .h_full()
                                .w(relative(gm_share / 100.0))
                                .bg(rgb(COL_AMBER)),
                        ),
                )
                .child(meta_row(
                    "增益图预估",
                    format!("+{} (+{:.1}% vs SDR)", fmt_bytes(est_gm), delta_pct),
                ))
                .when(selected_count > 1, |this| {
                    this.child(meta_row(
                        "批量总预估",
                        format!(
                            "已选 {selected_count} 张 · 约 {}",
                            fmt_bytes(batch_est_total)
                        ),
                    ))
                })
                .when(cfg.gainmap_quality >= 97, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_AMBER))
                            .child("Q97–100 会让增益图体积暴涨，画质提升微乎其微"),
                    )
                })
                .into_any_element()
        } else {
            div().into_any_element()
        };

        let detail_section = div()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(section_title("精细参数"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("增益图缩放"),
                    )
                    .child(scale_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("增益图质量"),
                    )
                    .child(quality_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("目标峰值 (nit)"),
                    )
                    .child(peak_row),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("多通道 RGB (4:4:4)"),
                    )
                    .child(darkroom_switch(
                        "multichannel-switch",
                        cfg.multichannel,
                        is_baking,
                        cx.listener(|this, _, _, cx| {
                            if this.settings_drag_was_moved() {
                                return;
                            }
                            this.config.multichannel = !this.config.multichannel;
                            this.persist_session();
                            cx.notify();
                        }),
                    )),
            );

        let out_label = match &self.output_dir {
            Some(dir) => file_name(dir),
            None => "与 SDR 原图同目录".to_string(),
        };
        let has_gpu = self.gpu.is_some();
        let use_gpu_bake = self.use_gpu_bake;
        let output_section = div()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(section_title("输出规则"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("跳过已导出文件"),
                    )
                    .child(darkroom_switch(
                        "skip-existing-switch",
                        skip_existing,
                        is_baking,
                        cx.listener(|this, _, _, cx| {
                            if this.settings_drag_was_moved() {
                                return;
                            }
                            let next = !this.skip_existing;
                            this.set_skip_existing(next, cx);
                        }),
                    )),
            )
            .when(has_gpu, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(COL_SECONDARY))
                                        .child("使用 wgpu GPU 计算导出"),
                                )
                                .child(darkroom_switch(
                                    "gpu-bake-switch",
                                    use_gpu_bake,
                                    is_baking,
                                    cx.listener(|this, _, _, cx| {
                                        if this.settings_drag_was_moved() {
                                            return;
                                        }
                                        this.use_gpu_bake = !this.use_gpu_bake;
                                        this.persist_session();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(COL_MUTED))
                                        .child(
                                            "默认 CPU Rayon 导出更快；HDR 视口可用时用 wgpu，macOS 使用 SDR 色调映射回退",
                                        ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(COL_SECONDARY))
                            .child("输出目录"),
                    )
                    .child(div().text_xs().text_color(rgb(COL_MUTED)).child(out_label))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(action_button_with_icon(
                                "pick-out-dir",
                                Some(LucideIcon::FolderOpen),
                                "更改",
                                BtnKind::Outline,
                                is_baking,
                                cx.listener(|this, _, _, cx| {
                                    if this.settings_drag_was_moved() {
                                        return;
                                    }
                                    this.prompt_output_dir(cx);
                                }),
                            ))
                            .when(has_custom_out, |this| {
                                this.child(action_button_with_icon(
                                    "reset-out-dir",
                                    Some(LucideIcon::RotateCcw),
                                    "重置",
                                    BtnKind::Ghost,
                                    is_baking,
                                    cx.listener(|this, _, _, cx| {
                                        if this.settings_drag_was_moved() {
                                            return;
                                        }
                                        this.set_output_dir(None, cx);
                                    }),
                                ))
                            }),
                    ),
            );

        let current_info: AnyElement = if let Some(idx) = selected_idx {
            let row = &self.rows[idx];
            let match_by = if row.pair.matched_by_doc_id {
                "XMP OriginalDocumentID"
            } else {
                "文件名回退"
            };
            let sdr_gamut = row
                .pair
                .sdr
                .gamut()
                .map(|g| g.short_label())
                .unwrap_or("Unknown");
            let existing_out_desc = match fs::metadata(&row.pair.output_path) {
                Ok(meta) => {
                    let sz = meta.len() as usize;
                    let sdr_sz = row.pair.sdr.file_size();
                    let pct = if sdr_sz > 0 {
                        ((sz as f64 - sdr_sz as f64) / sdr_sz as f64) * 100.0
                    } else {
                        0.0
                    };
                    format!(
                        "{} · {} ({:+.1}%)",
                        file_name(&row.pair.output_path),
                        fmt_bytes(sz),
                        pct
                    )
                }
                Err(_) => format!("{}（未导出）", file_name(&row.pair.output_path)),
            };
            let mut card = div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_3()
                .rounded_lg()
                .bg(rgb(COL_CARD))
                .child(section_title("当前照片信息"))
                .child(meta_row("配对依据", match_by.to_string()))
                .child(meta_row(
                    "SDR 底图",
                    format!(
                        "{} · {} · {}",
                        file_name(&row.pair.sdr.path),
                        fmt_bytes(row.pair.sdr.file_size()),
                        sdr_gamut,
                    ),
                ))
                .child(meta_row(
                    "HDR 源图",
                    format!(
                        "{} · {} · {}",
                        file_name(&row.pair.hdr.path),
                        fmt_bytes(row.pair.hdr.file_size()),
                        row.pair.hdr.hdr_detail_label(),
                    ),
                ))
                .child(meta_row("输出文件", existing_out_desc));
            if self.preview_loading {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(COL_MUTED))
                        .child("正在解码预览…"),
                );
            }
            if let Some(err) = &self.preview_error {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(COL_RED))
                        .child(format!("预览解码失败：{err}")),
                );
            }
            card.into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(rgb(COL_MUTED))
                .child("选择一组照片以查看配对信息与预览。")
                .into_any_element()
        };

        let result_card: AnyElement = match selected_idx.map(|idx| &self.rows[idx].status) {
            Some(RowStatus::Done(outcome)) => {
                let gm_pct = if outcome.total_bytes > 0 {
                    (outcome.gainmap_bytes as f64 / outcome.total_bytes as f64) * 100.0
                } else {
                    0.0
                };
                let base_pct = 100.0 - gm_pct;
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(COL_BORDER))
                    .bg(rgb(COL_CARD))
                    .child(section_title("导出结果"))
                    .child(meta_row("总大小", fmt_bytes(outcome.total_bytes)))
                    .child(meta_row(
                        "底图与增益图占比",
                        format!(
                            "底图 {} ({:.1}%) · 增益图 {} ({:.1}%)",
                            fmt_bytes(outcome.base_bytes),
                            base_pct,
                            fmt_bytes(outcome.gainmap_bytes),
                            gm_pct
                        ),
                    ))
                    .child(meta_row(
                        "GainMap 尺寸/采样",
                        format!(
                            "{}×{} · {} · 峰值 {:.0} nit",
                            outcome.gm_width,
                            outcome.gm_height,
                            outcome.gm_subsampling,
                            outcome.target_peak_nits
                        ),
                    ))
                    .child(meta_row("计算引擎", outcome.backend_label.clone()))
                    .child(meta_row(
                        "分阶段耗时",
                        format!(
                            "总计 {:.0} ms · 解码 {:.0} ms · 计算 {:.0} ms · 编码 {:.0} ms",
                            outcome.elapsed_ms,
                            outcome.decode_ms,
                            outcome.compute_ms,
                            outcome.encode_ms
                        ),
                    ))
                    .into_any_element()
            }
            Some(RowStatus::Failed(err)) => div()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(COL_RED))
                .bg(rgb(0x3A1214))
                .text_xs()
                .text_color(rgb(COL_RED))
                .child(format!("导出失败：{err}"))
                .into_any_element(),
            _ => div().into_any_element(),
        };

        div()
            .flex_none()
            .w(px(308.))
            .h_full()
            .bg(rgb(COL_SIDEBAR))
            .border_l_1()
            .border_color(rgb(COL_BORDER))
            .child(
                div()
                    .id("settings-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&settings_scroll)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, ev: &MouseDownEvent, _window, _cx| {
                            let offset = scroll_for_down.offset();
                            drag_for_down.set(Some(SettingsDrag {
                                start_y: ev.position.y,
                                start_x: ev.position.x,
                                start_offset_x: offset.x,
                                start_offset_y: offset.y,
                                moved: false,
                            }));
                        }),
                    )
                    .on_mouse_move(cx.listener(move |_this, ev: &MouseMoveEvent, _window, cx| {
                        let Some(mut drag) = drag_for_move.get() else {
                            return;
                        };
                        if !ev.dragging() {
                            drag_for_move.set(None);
                            if drag.moved {
                                cx.notify();
                            }
                            return;
                        }
                        let dx = ev.position.x - drag.start_x;
                        let dy = ev.position.y - drag.start_y;
                        if !drag.moved {
                            if dx.as_f32().abs() < 4.0 && dy.as_f32().abs() < 4.0 {
                                return;
                            }
                            drag.moved = true;
                        }
                        let max = scroll_for_move.max_offset();
                        let next_x = (drag.start_offset_x + dx).clamp(-max.x, px(0.0));
                        let next_y = (drag.start_offset_y + dy).clamp(-max.y, px(0.0));
                        scroll_for_move.set_offset(point(next_x, next_y));
                        drag_for_move.set(Some(drag));
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |_this, _ev: &MouseUpEvent, _window, cx| {
                            if let Some(drag) = drag_for_up.take()
                                && drag.moved
                            {
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_3()
                            .child(presets_section)
                            .child(detail_section)
                            .child(estimate_card)
                            .child(output_section)
                            .child(current_info)
                            .child(result_card),
                    ),
            )
    }
}

fn estimate_output_bytes(sdr: &crate::jpeg::JpegSummary, cfg: &BakeConfig) -> (usize, usize) {
    let scale = cfg.scale.max(1);
    let gm_pixels = (sdr.width / scale).max(1) as f64 * (sdr.height / scale).max(1) as f64;
    // Calibrated against real 3.5MP and 30MP camera exports with jpeg-encoder (4:4:4 vs 4:0:0).
    let base_bpp = if cfg.multichannel { 0.39 } else { 0.085 };
    let q = cfg.gainmap_quality as f64;
    let q_factor = if q >= 98.0 {
        1.0 + (q - 90.0) * 0.34
    } else if q >= 90.0 {
        1.0 + (q - 90.0) * 0.12
    } else {
        (1.0 - (90.0 - q) * 0.025).max(0.25)
    };
    let est_gm = (gm_pixels * base_bpp * q_factor).round() as usize;
    (sdr.primary_size.saturating_add(est_gm), est_gm)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn fmt_bytes(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

impl Render for StudioApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toolbar = self.render_toolbar(cx);
        let left = self.render_left_pane(cx);
        let center = self.render_center_pane(cx);
        let right = self.render_right_pane(cx);
        let focus_handle = self.focus_handle.clone();

        div()
            .id("studio-root")
            .track_focus(&focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                this.handle_key_down(ev, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_inputs(paths.paths().to_vec(), cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .flex()
            .flex_col()
            .size_full()
            .font_family("Microsoft YaHei UI")
            .bg(rgb(COL_CANVAS))
            .text_color(rgb(COL_TEXT))
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(left)
                    .child(center)
                    .child(right),
            )
    }
}
