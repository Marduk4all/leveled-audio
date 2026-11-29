//! Leveled Audio – einfache Oberfläche: importieren, einstellen, exportieren.
// Unter Windows kein Konsolenfenster öffnen.
#![cfg_attr(windows, windows_subsystem = "windows")]

use leveled_audio_gui::app::{APP_NAME, App, WINDOW_TITLE};

fn main() -> eframe::Result {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        // Groß genug, dass Eingabe, Einstellungen, Vorschau samt Wellenform und
        // Export ohne Scrollen sichtbar sind; die App verkleinert das im ersten
        // Bild auf die Bildschirmgröße (`App::fit_to_screen`).
        .with_inner_size(leveled_audio_gui::app::START_SIZE)
        .with_min_inner_size([460.0, 360.0])
        .with_drag_and_drop(true);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    eframe::run_native(
        APP_NAME,
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
