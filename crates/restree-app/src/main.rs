#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use app::ResTreeApp;
use eframe::egui;

// On macOS this becomes the Dock and app-switcher icon, so use the full app
// icon with its background and standard grid padding. Elsewhere it is the
// window/title-bar icon, where the simplified mark reads better at small sizes.
#[cfg(target_os = "macos")]
const WINDOW_ICON: &[u8] = include_bytes!("../../../docs/logo/png/icon-256.png");
#[cfg(not(target_os = "macos"))]
const WINDOW_ICON: &[u8] = include_bytes!("../../../docs/logo/png/window-icon-64.png");

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ResTree")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([640.0, 420.0])
            .with_app_id("restree")
            .with_icon(window_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "ResTree",
        options,
        Box::new(|cc| Ok(Box::new(ResTreeApp::new(cc)))),
    )
}

/// The embedded window icon: the full app icon on macOS (Dock and app
/// switcher), the simplified mark elsewhere (title bar). The executable and
/// `.app` icons come from `docs/logo/restree.ico` and `docs/logo/restree.icns`.
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(WINDOW_ICON).expect("embedded window icon is a valid PNG")
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_window_icon_decodes() {
        let icon = super::window_icon();
        let expected: u32 = if cfg!(target_os = "macos") { 256 } else { 64 };
        assert_eq!((icon.width, icon.height), (expected, expected));
        assert_eq!(icon.rgba.len(), expected as usize * expected as usize * 4);
    }
}
