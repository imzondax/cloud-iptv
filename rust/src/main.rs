//! Cloud IPTV, the Rust port. The screens live in `ui`.

// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ui;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        // The video is drawn with OpenGL, see `video.rs`.
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title("Cloud IPTV")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../assets/logo.png")).unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native("Cloud IPTV", options, Box::new(|cc| Ok(Box::new(ui::App::new(cc)?))))
}
