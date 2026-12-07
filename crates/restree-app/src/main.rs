#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use app::ResTreeApp;
use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ResTree")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([640.0, 420.0])
            .with_app_id("restree"),
        ..Default::default()
    };

    eframe::run_native(
        "ResTree",
        options,
        Box::new(|cc| Ok(Box::new(ResTreeApp::new(cc)))),
    )
}
