#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use ultrahdr_desktop::app::StudioApp;
use ultrahdr_desktop::gpu::GpuContext;

fn main() {
    let initial_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let gpu: Option<Arc<GpuContext>> = GpuContext::new().ok();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("UltraHDR 暗房".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            let gpu_for_window = gpu.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                let gpu = gpu_for_window.clone();
                cx.new(|cx| StudioApp::new(initial_paths, gpu, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
