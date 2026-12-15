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

#[cfg(test)]
mod icon_assets {
    use super::WINDOW_ICON;
    use std::collections::BTreeMap;

    fn png_color_type(bytes: &[u8]) -> u8 {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
        bytes[25]
    }

    fn ico_pngs(bytes: &[u8]) -> BTreeMap<u32, &[u8]> {
        assert_eq!(&bytes[0..4], b"\x00\x00\x01\x00");
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        let mut entries = BTreeMap::new();
        for i in 0..count {
            let at = 6 + i * 16;
            let size = if bytes[at] == 0 {
                256
            } else {
                u32::from(bytes[at])
            };
            let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
            let off = u32::from_le_bytes(bytes[at + 12..at + 16].try_into().unwrap()) as usize;
            entries.insert(size, &bytes[off..off + len]);
        }
        entries
    }

    #[test]
    fn every_ico_entry_is_rgba_png() {
        let ico = include_bytes!("../../../docs/logo/restree.ico");
        let entries = ico_pngs(ico);
        assert_eq!(
            entries.keys().copied().collect::<Vec<_>>(),
            vec![16, 24, 32, 48, 64, 128, 256]
        );
        for (size, png) in entries {
            assert_eq!(png_color_type(png), 6, "icon {size} is not RGBA");
        }
    }

    #[test]
    fn ico_entries_match_the_png_exports() {
        let ico = include_bytes!("../../../docs/logo/restree.ico");
        let entries = ico_pngs(ico);
        assert_eq!(
            entries[&16],
            include_bytes!("../../../docs/logo/png/icon-16.png")
        );
        assert_eq!(
            entries[&256],
            include_bytes!("../../../docs/logo/png/icon-256.png")
        );
    }

    #[test]
    fn small_icons_keep_full_bleed_rgba() {
        assert_eq!(
            png_color_type(include_bytes!("../../../docs/logo/png/icon-16.png")),
            6
        );
        if !cfg!(target_os = "macos") {
            assert_eq!(png_color_type(WINDOW_ICON), 6);
        }
        let size = if cfg!(target_os = "macos") { 256 } else { 64 };
        assert_eq!(WINDOW_ICON[16..20], (size as u32).to_be_bytes());
        assert_eq!(WINDOW_ICON[20..24], (size as u32).to_be_bytes());
    }
}
