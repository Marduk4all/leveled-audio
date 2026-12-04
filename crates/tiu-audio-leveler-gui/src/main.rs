//! TIU Audio Leveler – einfache Oberfläche: importieren, einstellen, exportieren.
// Unter Windows kein Konsolenfenster öffnen.
#![cfg_attr(windows, windows_subsystem = "windows")]

use tiu_audio_leveler_gui::app::{APP_NAME, App, VERSION, WINDOW_TITLE};

fn main() -> eframe::Result {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title(format!("{WINDOW_TITLE} · v{VERSION}"))
        // Groß genug, dass Eingabe, Einstellungen, Vorschau samt Wellenform und
        // Export ohne Scrollen sichtbar sind; die App verkleinert das im ersten
        // Bild auf die Bildschirmgröße (`App::fit_to_screen`).
        .with_inner_size(tiu_audio_leveler_gui::app::START_SIZE)
        .with_min_inner_size([460.0, 360.0])
        .with_drag_and_drop(true);
    // Fenster-/Dock-Icon in voller Auflösung (1024 px): macOS ersetzt damit zur
    // Laufzeit das Icon des App-Pakets – mit 256 px wirkte es im Dock hochskaliert.
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))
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
