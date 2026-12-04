//! Oberfläche (egui): ein Fenster mit Eingabe, Einstellungen, Verarbeitung
//! und Ergebnis (PLAN Phase 6). Exportiert wird neben die Originaldateien
//! (`<Name>-leveled-<Preset>.wav`); vorhandene Ziele nur nach Rückfrage.

use crate::i18n::Lang;
use crate::job::{self, Existing, Outcome, Request};
use crate::preview::{self, Preview};
use crate::wave;
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiu_audio_leveler_cli::summary::{FileOutcome, JsonMeta, Status, annotate_preset, write_json};
use tiu_audio_leveler_pipeline::{
    CancelToken, LoudnessMode, PARAM_GROUPS, PARAMS, PRESET_NAMES, ParamKind, ParamSpec, Pass,
    ProgressSink, Settings, lookup, settings_table,
};
use tiu_audio_leveler_playback::{Clip, Player, Source};

/// Name des Programms (Fenstertitel, App-Bundle).
pub const APP_NAME: &str = "TIU Audio Leveler";

/// Programmversion (aus Cargo.toml), in Kopfzeile und Fenstertitel.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Fenstertitel: Programmname plus Verfahren (die Version hängt `main` an).
pub const WINDOW_TITLE: &str = "TIU Audio Leveler – Smart Voice Leveling";

/// Projekt-Website (GitHub Pages; deutsche Seite unter `de/`).
pub const WEBSITE: &str = "https://marduk4all.github.io/tiu-audio-leveler/";

/// Fenstergröße beim Start: alles sichtbar, auch mit fertiger Vorschau.
pub const START_SIZE: [f32; 2] = [720.0, 930.0];

/// Farben der Oberfläche (passend zum Programm-Icon).
pub(crate) mod theme {
    use eframe::egui::{Color32, CornerRadius, Stroke, Visuals};

    /// Indigo (Icon oben).
    pub const ACCENT: Color32 = Color32::from_rgb(0x4C, 0x3B, 0xCF);
    /// Türkis (Icon unten).
    pub const TEAL: Color32 = Color32::from_rgb(0x0E, 0x8F, 0x84);
    pub const GOLD: Color32 = Color32::from_rgb(0xE8, 0xA3, 0x1A);
    pub const OK: Color32 = Color32::from_rgb(0x1B, 0x8A, 0x4B);
    pub const ERROR: Color32 = Color32::from_rgb(0xC6, 0x28, 0x28);
    /// Helles Lavendel (Scrollleiste).
    pub const GHOST: Color32 = Color32::from_rgb(0xDC, 0xD8, 0xF6);
    /// Wellenform Original: Spitze (hell) und RMS.
    pub const WAVE_A_PEAK: Color32 = Color32::from_rgb(0xBD, 0xB8, 0xDE);
    pub const WAVE_A_RMS: Color32 = Color32::from_rgb(0x76, 0x70, 0xA8);
    /// Wellenform Ergebnis: Spitze (hell); RMS in Türkis.
    pub const WAVE_B_PEAK: Color32 = Color32::from_rgb(0x8A, 0xD1, 0xC9);
    /// Hintergrund der Export-Leiste.
    pub const BAR: Color32 = Color32::from_rgb(0xEC, 0xEA, 0xFB);

    pub fn visuals() -> Visuals {
        let mut v = Visuals::light();
        v.panel_fill = Color32::from_rgb(0xF7, 0xF7, 0xFC);
        v.window_fill = Color32::WHITE;
        v.faint_bg_color = Color32::from_rgb(0xF0, 0xEF, 0xFA);
        v.extreme_bg_color = Color32::WHITE;
        v.hyperlink_color = ACCENT;
        v.error_fg_color = ERROR;
        v.warn_fg_color = GOLD;
        v.selection.bg_fill = Color32::from_rgb(0xC9, 0xC3, 0xF5);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        let r = CornerRadius::same(6);
        let w = &mut v.widgets;
        w.inactive.weak_bg_fill = Color32::from_rgb(0xE6, 0xE4, 0xF7);
        w.inactive.bg_fill = Color32::from_rgb(0xD9, 0xD5, 0xF5);
        w.hovered.weak_bg_fill = Color32::from_rgb(0xD6, 0xD1, 0xF6);
        w.hovered.bg_fill = Color32::from_rgb(0xC9, 0xC3, 0xF5);
        w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        w.active.weak_bg_fill = Color32::from_rgb(0xB8, 0xB0, 0xF0);
        w.active.bg_fill = ACCENT;
        w.active.bg_stroke = Stroke::new(1.0, ACCENT);
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            s.corner_radius = r;
        }
        v.slider_trailing_fill = true;
        v
    }
}

/// Abschnittsüberschrift mit farbiger Nummer.
fn section(ui: &mut egui::Ui, nr: &str, title: &str) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        egui::Frame::new()
            .fill(theme::ACCENT)
            .corner_radius(egui::CornerRadius::same(11))
            .inner_margin(egui::Margin::symmetric(7, 1))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(nr).strong().color(egui::Color32::WHITE));
            });
        ui.label(
            egui::RichText::new(title)
                .heading()
                .strong()
                .color(theme::ACCENT),
        );
    });
    ui.add_space(2.0);
}

/// Fortschritt je Datei: (erledigt, gesamt, Durchgang).
#[derive(Default)]
struct ProgressState {
    files: BTreeMap<usize, (u64, u64, &'static str)>,
    done: usize,
    /// Dateien, deren Verarbeitung beendet ist (für die Vorschau).
    finished: usize,
}

struct GuiProgress {
    ctx: egui::Context,
    state: Mutex<ProgressState>,
}

impl GuiProgress {
    fn repaint(&self) {
        self.ctx.request_repaint();
    }
}

impl ProgressSink for GuiProgress {
    fn file_started(&self, id: usize, frames: u64, passes: u32) {
        let mut s = self.state.lock().expect("Mutex");
        s.files
            .insert(id, (0, frames * passes as u64, Pass::Analyze.label()));
        drop(s);
        self.repaint();
    }
    fn advance(&self, id: usize, pass: Pass, frames: u64) {
        if let Some(f) = self.state.lock().expect("Mutex").files.get_mut(&id) {
            f.0 += frames;
            f.2 = pass.label();
        }
        self.repaint();
    }
    fn pass_added(&self, id: usize, frames: u64) {
        if let Some(f) = self.state.lock().expect("Mutex").files.get_mut(&id) {
            f.1 += frames;
        }
    }
    fn file_finished(&self, id: usize) {
        let mut s = self.state.lock().expect("Mutex");
        s.files.remove(&id);
        s.finished += 1;
        drop(s);
        self.repaint();
    }
}

struct Running {
    cancel: CancelToken,
    progress: Arc<GuiProgress>,
    names: Vec<String>,
    result: Arc<Mutex<Option<Outcome>>>,
    started: Instant,
    /// Ordner der ersten Ausgabe (für „Ordner öffnen“).
    folder: Option<PathBuf>,
}

/// Laufende Vorschau-Berechnung.
struct PreviewJob {
    cancel: CancelToken,
    progress: Arc<GuiProgress>,
    result: Arc<Mutex<Option<Result<Preview, String>>>>,
}

struct Finished {
    outcome: Outcome,
    settings: Settings,
    folder: Option<PathBuf>,
    cancelled: bool,
    seconds: f64,
}

pub struct App {
    /// Sprache der Oberfläche (Start: Englisch).
    pub lang: Lang,
    inputs: Vec<PathBuf>,
    recursive: bool,
    wav_count: Result<usize, String>,
    settings: Settings,
    /// Grundlage für „Zurücksetzen“ (eingebautes Preset oder geladene Datei).
    base: Settings,
    preset_label: String,
    jobs: usize,
    running: Option<Running>,
    finished: Option<Finished>,
    message: Option<(bool, String)>,
    /// Offene Rückfrage: diese Zieldateien existieren schon.
    confirm: Option<Vec<PathBuf>>,
    /// WAV-Dateien der Eingaben (Auswahl für die Vorschau).
    preview_files: Vec<PathBuf>,
    preview_file: Option<PathBuf>,
    preview: Option<Preview>,
    preview_job: Option<PreviewJob>,
    preview_error: Option<String>,
    /// Sichtbarer Ausschnitt der Wellenform (`None`: ganze Datei).
    view: Option<(f64, f64)>,
    player: Player,
    /// Original beim Abhören auf die Lautheit des Ergebnisses bringen.
    match_loudness: bool,
    /// Fenstergröße schon an den Bildschirm angepasst?
    fitted: bool,
    /// Flaggen der Sprachumschaltung (beim ersten Frame geladen).
    flags: Option<[egui::TextureHandle; 2]>,
    /// Programm-Icon für die Kopfzeile mit der Pixeldichte, für die es
    /// erzeugt wurde (bei anderer Dichte neu erzeugt).
    logo: Option<(f32, egui::TextureHandle)>,
}

fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(theme::visuals());
        let settings = Settings::default();
        App {
            lang: Lang::default(),
            inputs: Vec::new(),
            recursive: true,
            wav_count: Ok(0),
            base: settings.clone(),
            settings,
            preset_label: "podcast-stereo".into(),
            jobs: default_jobs(),
            running: None,
            finished: None,
            message: None,
            confirm: None,
            preview_files: Vec::new(),
            preview_file: None,
            preview: None,
            preview_job: None,
            preview_error: None,
            view: None,
            player: Player::default(),
            match_loudness: true,
            fitted: false,
            flags: None,
            logo: None,
        }
    }

    /// Einmal beim Start: Fenster auf den Bildschirm begrenzen (kleine Laptops).
    fn fit_to_screen(&mut self, ctx: &egui::Context) {
        if self.fitted {
            return;
        }
        let Some(m) = ctx.input(|i| i.viewport().monitor_size) else {
            return;
        };
        self.fitted = true;
        // Platz für Menüleiste, Titelleiste und Dock lassen.
        let w = START_SIZE[0].min(m.x - 40.0);
        let h = START_SIZE[1].min(m.y - 110.0);
        if w < START_SIZE[0] || h < START_SIZE[1] {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
        }
    }

    /// Liegt eine Vorschau vor?
    pub fn has_preview(&self) -> bool {
        self.preview.is_some()
    }

    /// Wird gerade eine Vorschau berechnet?
    pub fn is_previewing(&self) -> bool {
        self.preview_job.is_some()
    }

    /// Läuft gerade ein Export?
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Ist ein Export abgeschlossen (Ergebnis wird angezeigt)?
    pub fn is_finished(&self) -> bool {
        self.finished.is_some()
    }

    /// Dateien oder Ordner hinzufügen (wie per Dialog oder Drag & Drop).
    pub fn add_inputs(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if !self.inputs.contains(&p) {
                self.inputs.push(p);
            }
        }
        self.recount();
    }

    fn recount(&mut self) {
        self.wav_count =
            job::count_inputs(&self.inputs, self.recursive).map_err(|e| format!("{e:#}"));
        self.preview_files = job::input_files(&self.inputs, self.recursive).unwrap_or_default();
        if self
            .preview_file
            .as_ref()
            .is_none_or(|f| !self.preview_files.contains(f))
        {
            self.preview_file = self.preview_files.first().cloned();
        }
    }

    /// „Vorschau berechnen“: gewählte Datei mit den aktuellen Einstellungen rechnen.
    fn start_preview(&mut self, ctx: &egui::Context) {
        let Some(file) = self.preview_file.clone() else {
            return;
        };
        self.player.stop();
        self.preview_error = None;
        let cancel = CancelToken::new();
        let progress = Arc::new(GuiProgress {
            ctx: ctx.clone(),
            state: Mutex::new(ProgressState::default()),
        });
        let result = Arc::new(Mutex::new(None));
        let settings = self.settings.clone();
        {
            let (cancel, progress, result, ctx) = (
                cancel.clone(),
                progress.clone(),
                result.clone(),
                ctx.clone(),
            );
            std::thread::spawn(move || {
                let r = preview::compute(&file, &settings, &*progress, &cancel);
                *result.lock().expect("Mutex") = Some(r);
                ctx.request_repaint();
            });
        }
        self.preview_job = Some(PreviewJob {
            cancel,
            progress,
            result,
        });
    }

    fn poll_preview(&mut self) {
        let Some(r) = self
            .preview_job
            .as_ref()
            .and_then(|j| j.result.lock().expect("Mutex").take())
        else {
            return;
        };
        let cancelled = self
            .preview_job
            .take()
            .is_some_and(|j| j.cancel.is_cancelled());
        match r {
            Ok(p) => {
                // erst den alten Clip schließen, dann die alte temporäre Datei verwerfen
                self.player.set_clip(None);
                match Clip::open(&p.input, p.output.path()) {
                    Ok(c) => {
                        self.player.set_clip(Some(c));
                        // gleich das Ergebnis hören, nicht das Original
                        self.player.set_source(Source::B);
                    }
                    Err(e) => self.preview_error = Some(e),
                }
                self.view = None;
                self.preview = Some(p);
            }
            Err(e) if !cancelled => self.preview_error = Some(e),
            Err(_) => {}
        }
    }

    fn toggle_play(&mut self) {
        if self.player.is_playing() {
            self.player.stop();
        } else if let Err(e) = self.player.play() {
            self.preview_error = Some(e);
        }
    }

    fn request(&self) -> Request {
        Request {
            inputs: self.inputs.clone(),
            recursive: self.recursive,
            settings: self.settings.clone(),
            preset_label: self.preset_label.clone(),
            jobs: self.jobs,
        }
    }

    /// „Start“: erst prüfen, ob Zieldateien schon existieren (dann Rückfrage).
    fn start(&mut self, ctx: &egui::Context) {
        self.message = None;
        match job::existing_outputs(&self.request()) {
            Ok(v) if !v.is_empty() => self.confirm = Some(v),
            Ok(_) => self.launch(ctx, Existing::Error),
            Err(e) => self.message = Some((true, format!("{e:#}"))),
        }
    }

    fn launch(&mut self, ctx: &egui::Context, existing: Existing) {
        self.confirm = None;
        let req = self.request();
        let plan = match job::plan(&req, existing) {
            Ok(p) => p,
            Err(e) => {
                self.message = Some((true, format!("{e:#}")));
                return;
            }
        };
        let cancel = CancelToken::new();
        let progress = Arc::new(GuiProgress {
            ctx: ctx.clone(),
            state: Mutex::new(ProgressState::default()),
        });
        let result = Arc::new(Mutex::new(None));
        let names = plan.names.clone();
        let folder = plan.jobs.first().and_then(|j| match j {
            tiu_audio_leveler_cli::inputs::Job::Process { output, .. }
            | tiu_audio_leveler_cli::inputs::Job::Skip { output, .. } => {
                output.parent().map(Path::to_path_buf)
            }
        });
        {
            let (cancel, progress, result, ctx) = (
                cancel.clone(),
                progress.clone(),
                result.clone(),
                ctx.clone(),
            );
            std::thread::spawn(move || {
                let p = progress.clone();
                let on_done = move |_id: usize| {
                    p.state.lock().expect("Mutex").done += 1;
                    p.repaint();
                };
                let out = job::execute(&req, plan, &*progress, &cancel, &on_done);
                *result.lock().expect("Mutex") = Some(out);
                ctx.request_repaint();
            });
        }
        self.finished = None;
        self.running = Some(Running {
            cancel,
            progress,
            names,
            result,
            started: Instant::now(),
            folder,
        });
    }

    fn poll(&mut self) {
        let done = self
            .running
            .as_ref()
            .and_then(|r| r.result.lock().expect("Mutex").take());
        // `take()` erst, wenn das Ergebnis da ist (sonst ginge der laufende
        // Auftrag samt Status und Abbrechen-Knopf schon im nächsten Frame verloren).
        if let Some(outcome) = done
            && let Some(r) = self.running.take()
        {
            self.finished = Some(Finished {
                outcome,
                settings: self.settings.clone(),
                folder: r.folder,
                cancelled: r.cancel.is_cancelled(),
                seconds: r.started.elapsed().as_secs_f64(),
            });
        }
    }

    // ---------------------------------------------------------------- UI

    fn ui_input(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(l.t("Dateien hinzufügen…", "Add files…"))
                .clicked()
                && let Some(files) = rfd::FileDialog::new()
                    .add_filter("WAV", &["wav", "WAV"])
                    .pick_files()
            {
                self.add_inputs(files);
            }
            if ui
                .button(l.t("Ordner hinzufügen…", "Add folder…"))
                .clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                self.add_inputs([dir]);
            }
            if ui
                .checkbox(
                    &mut self.recursive,
                    l.t("Unterordner einbeziehen", "Include subfolders"),
                )
                .changed()
            {
                self.recount();
            }
            if !self.inputs.is_empty() && ui.button(l.t("Alle entfernen", "Remove all")).clicked() {
                self.inputs.clear();
                self.recount();
            }
        });
        ui.label(
            egui::RichText::new(l.t(
                "Dateien oder Ordner lassen sich auch ins Fenster ziehen.",
                "You can also drag files or folders into the window.",
            ))
            .weak(),
        );
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("inputs")
            .max_height(120.0)
            .show(ui, |ui| {
                for (i, p) in self.inputs.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text(l.t("Entfernen", "Remove"))
                            .clicked()
                        {
                            remove = Some(i);
                        }
                        let kind = if p.is_dir() { "📁" } else { "🎵" };
                        // Nur der Name, der volle Pfad beim Überfahren (Platz im kleinen Fenster).
                        let name = p.file_name().map_or_else(
                            || p.display().to_string(),
                            |n| n.to_string_lossy().into(),
                        );
                        ui.label(format!("{kind} {name}"))
                            .on_hover_text(p.display().to_string());
                    });
                }
            });
        if let Some(i) = remove {
            self.inputs.remove(i);
            self.recount();
        }
        match &self.wav_count {
            Ok(0) => ui.label(egui::RichText::new(l.t("0 WAV-Dateien", "0 WAV files")).weak()),
            Ok(n) => ui.label(
                egui::RichText::new(format!("{n} {}", l.t("WAV-Datei(en)", "WAV file(s)")))
                    .strong()
                    .color(theme::TEAL),
            ),
            Err(e) => ui.colored_label(theme::ERROR, e),
        };
    }

    /// Rückfrage, wenn Zieldateien schon existieren.
    fn ui_confirm(&mut self, ctx: &egui::Context) {
        let Some(list) = &self.confirm else {
            return;
        };
        let l = self.lang;
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("overwrite")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            ui.label(
                egui::RichText::new(l.t("Dateien überschreiben?", "Overwrite files?"))
                    .heading()
                    .strong()
                    .color(theme::ACCENT),
            );
            ui.label(format!(
                "{} {}",
                list.len(),
                l.t(
                    "Zieldatei(en) gibt es schon:",
                    "output file(s) already exist:"
                )
            ));
            for p in list.iter().take(8) {
                ui.monospace(
                    p.file_name()
                        .map_or(String::new(), |n| n.to_string_lossy().into()),
                );
            }
            if list.len() > 8 {
                ui.label(format!("… {} {}", l.t("und", "and"), list.len() - 8));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(l.t("Überschreiben", "Overwrite"))
                                .color(egui::Color32::WHITE),
                        )
                        .fill(theme::ACCENT),
                    )
                    .clicked()
                {
                    choice = Some(Some(Existing::Overwrite));
                }
                if ui
                    .button(l.t("Vorhandene überspringen", "Skip existing"))
                    .clicked()
                {
                    choice = Some(Some(Existing::Skip));
                }
                if ui.button(l.t("Abbrechen", "Cancel")).clicked() {
                    choice = Some(None);
                }
            });
        });
        match choice {
            Some(Some(e)) => self.launch(ctx, e),
            Some(None) => self.confirm = None,
            None => {}
        }
    }

    fn ui_presets(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.horizontal_wrapped(|ui| {
            let preset_label = ui.label("Preset");
            let mut chosen = None;
            egui::ComboBox::from_id_salt("preset")
                .selected_text(&self.preset_label)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for name in PRESET_NAMES {
                        if ui
                            .selectable_label(self.preset_label == name, name)
                            .on_hover_text(l.preset(name))
                            .clicked()
                        {
                            chosen = Some(name);
                        }
                    }
                })
                .response
                .labelled_by(preset_label.id);
            if let Some(name) = chosen {
                self.settings = Settings::preset(name).expect("eingebautes Preset");
                self.base = self.settings.clone();
                self.preset_label = name.to_string();
            }
            if ui.button(l.t("Laden…", "Load…")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Preset", &["toml"])
                    .pick_file()
            {
                self.load_preset(&path);
            }
            if ui.button(l.t("Speichern…", "Save…")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Preset", &["toml"])
                    .set_file_name(format!("{}.toml", self.preset_label))
                    .save_file()
            {
                let label = path.file_stem().map_or(self.preset_label.clone(), |s| {
                    s.to_string_lossy().into_owned()
                });
                let text = annotate_preset(&self.settings.to_preset_toml(&label));
                self.message = Some(match std::fs::write(&path, text) {
                    Ok(()) => (
                        false,
                        format!(
                            "{}: {}",
                            l.t("Preset gespeichert", "Preset saved"),
                            path.display()
                        ),
                    ),
                    Err(e) => (true, format!("{}: {e}", path.display())),
                });
            }
            if ui
                .button(l.t("Zurücksetzen", "Reset"))
                .on_hover_text(l.t(
                    "Alle Werte auf das gewählte bzw. geladene Preset zurücksetzen",
                    "Reset all values to the selected or loaded preset",
                ))
                .clicked()
            {
                self.settings = self.base.clone();
            }
        });
        ui.label(egui::RichText::new(l.preset(&self.preset_label)).weak());
    }

    fn load_preset(&mut self, path: &Path) {
        let r = std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|t| Settings::from_preset_toml(&t))
            .and_then(|s| s.validate().map(|_| s));
        match r {
            Ok(s) => {
                self.settings = s.clone();
                self.base = s;
                self.preset_label = path
                    .file_stem()
                    .map_or("preset".into(), |s| s.to_string_lossy().into_owned());
                self.message = Some((
                    false,
                    format!(
                        "{}: {}",
                        self.lang.t("Preset geladen", "Preset loaded"),
                        path.display()
                    ),
                ));
            }
            Err(e) => self.message = Some((true, format!("{}: {e}", path.display()))),
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        let table = settings_table(&self.settings);
        let mut changes: Vec<(&'static str, toml::Value)> = Vec::new();
        for group in PARAM_GROUPS {
            let params: Vec<&ParamSpec> = PARAMS.iter().filter(|p| p.group == group).collect();
            egui::CollapsingHeader::new(l.group(group))
                .id_salt(group)
                .default_open(false)
                .show(ui, |ui| {
                    let grid =
                        |ui: &mut egui::Ui, id: &str, primary: bool, changes: &mut Vec<_>| {
                            egui::Grid::new(id)
                                .num_columns(2)
                                .spacing([12.0, 4.0])
                                .show(ui, |ui| {
                                    for p in params.iter().filter(|p| p.primary == primary) {
                                        if let Some(v) = lookup(&table, p.key) {
                                            let (label, help) = l.param(p);
                                            let name = ui.label(label).on_hover_text(help);
                                            if let Some(nv) = param_widget(ui, l, p, v, name.id) {
                                                changes.push((p.key, nv));
                                            }
                                            ui.end_row();
                                        }
                                    }
                                });
                        };
                    grid(ui, &format!("{group}-p"), true, &mut changes);
                    if params.iter().any(|p| !p.primary) {
                        egui::CollapsingHeader::new(l.t("Feineinstellungen", "Fine tuning"))
                            .id_salt(format!("{group}-fein"))
                            .show(ui, |ui| {
                                grid(ui, &format!("{group}-f"), false, &mut changes)
                            });
                    }
                });
        }
        for (k, v) in changes {
            if let Err(e) = self.settings.set_value(k, v) {
                self.message = Some((true, e));
            }
        }
        if let Err(e) = self.settings.validate() {
            ui.colored_label(
                theme::ERROR,
                format!("{}: {e}", l.t("Ungültige Einstellung", "Invalid setting")),
            );
        }
    }

    fn ui_run(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let l = self.lang;
        if let Some(r) = &self.running {
            let st = r.progress.state.lock().expect("Mutex");
            let total = r.names.len();
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().color(theme::ACCENT));
                let (text, color) = if r.cancel.is_cancelled() {
                    (
                        l.t("Status: wird abgebrochen …", "Status: cancelling …")
                            .to_string(),
                        theme::GOLD,
                    )
                } else {
                    (
                        match l {
                            Lang::De => format!(
                                "Status: in Arbeit – {} von {total} Dateien fertig ({:.0} s)",
                                st.done,
                                r.started.elapsed().as_secs_f64()
                            ),
                            Lang::En => format!(
                                "Status: working – {} of {total} files done ({:.0} s)",
                                st.done,
                                r.started.elapsed().as_secs_f64()
                            ),
                        },
                        theme::ACCENT,
                    )
                };
                ui.label(egui::RichText::new(text).strong().color(color));
            });
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(st.done as f32 / total.max(1) as f32)
                        .text(format!(
                            "{} {} {total} {}",
                            st.done,
                            l.t("von", "of"),
                            l.t("Dateien", "files")
                        ))
                        .fill(theme::ACCENT)
                        .desired_width(320.0),
                );
                if r.cancel.is_cancelled() {
                    ui.label(l.t("wird abgebrochen …", "cancelling …"));
                } else if ui.button(l.t("Abbrechen", "Cancel")).clicked() {
                    r.cancel.cancel();
                }
            });
            for (id, (done, all, pass)) in &st.files {
                let frac = if *all > 0 {
                    *done as f32 / *all as f32
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(frac.min(1.0))
                        .text(format!("{}: {}", l.pass(pass), r.names[*id]))
                        .fill(theme::TEAL)
                        .desired_width(ui.available_width().min(600.0)),
                );
            }
        } else {
            let ok = self.settings.validate().is_ok() && matches!(self.wav_count, Ok(n) if n > 0);
            ui.horizontal_wrapped(|ui| {
                let enabled = ok && self.confirm.is_none();
                let label = egui::RichText::new(l.t("▶ Exportieren", "▶ Export"))
                    .strong()
                    .size(15.0);
                let button = if enabled {
                    egui::Button::new(label.color(egui::Color32::WHITE)).fill(theme::ACCENT)
                } else {
                    egui::Button::new(label)
                };
                if ui
                    .add_enabled(
                        enabled,
                        button
                            .min_size([130.0, 30.0].into())
                            .corner_radius(egui::CornerRadius::same(8)),
                    )
                    .on_hover_text(format!(
                        "{}: Name{}{}.wav",
                        l.t(
                            "Schreibt neben jede Originaldatei",
                            "Writes next to each original file"
                        ),
                        job::SUFFIX,
                        self.preset_label
                    ))
                    .clicked()
                {
                    self.start(ctx);
                }
                let jobs_label = ui.label(l.t("Parallele Dateien", "Parallel files"));
                ui.add(egui::Slider::new(&mut self.jobs, 1..=16))
                    .labelled_by(jobs_label.id);
                let weak = ui.visuals().weak_text_color();
                let (text, color) = match &self.finished {
                    _ if !ok => (
                        l.t(
                            "Status: bereit, sobald WAV-Dateien hinzugefügt sind",
                            "Status: ready once WAV files are added",
                        )
                        .to_string(),
                        weak,
                    ),
                    None => (
                        l.t("Status: bereit", "Status: ready").to_string(),
                        theme::TEAL,
                    ),
                    Some(f) if f.cancelled => (
                        l.t("Status: abgebrochen", "Status: cancelled").to_string(),
                        theme::GOLD,
                    ),
                    Some(f) => {
                        let err = f.outcome.files.iter().filter(|o| o.is_error()).count();
                        if err > 0 {
                            (
                                match l {
                                    Lang::De => format!("Status: fertig, {err} Fehler"),
                                    Lang::En => format!("Status: done, {err} error(s)"),
                                },
                                theme::ERROR,
                            )
                        } else {
                            (
                                l.t("Status: fertig ✔", "Status: done ✔").to_string(),
                                theme::OK,
                            )
                        }
                    }
                };
                ui.label(egui::RichText::new(text).strong().color(color));
            });
        }
        if let Some((err, m)) = &self.message {
            let color = if *err { theme::ERROR } else { theme::OK };
            ui.colored_label(color, m);
        }
    }

    fn ui_preview(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let l = self.lang;
        if self.preview_files.is_empty() {
            ui.label(
                egui::RichText::new(l.t(
                    "Füge zuerst WAV-Dateien hinzu, dann lässt sich eine davon vorab anhören.",
                    "Add WAV files first, then you can listen to one of them before exporting.",
                ))
                .weak(),
            );
            return;
        }
        let name = |p: &Path| {
            p.file_name()
                .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
        };
        ui.horizontal_wrapped(|ui| {
            let file_label = ui.label(l.t("Datei", "File"));
            let selected = self.preview_file.as_deref().map(name).unwrap_or_default();
            egui::ComboBox::from_id_salt("preview-file")
                .selected_text(selected)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for f in &self.preview_files {
                        ui.selectable_value(&mut self.preview_file, Some(f.clone()), name(f))
                            .on_hover_text(f.display().to_string());
                    }
                })
                .response
                .labelled_by(file_label.id);
            if self.preview_job.is_none() {
                let enabled = self.running.is_none()
                    && self.preview_file.is_some()
                    && self.settings.validate().is_ok();
                let label = egui::RichText::new(l.t("Vorschau berechnen", "Calculate preview"))
                    .strong()
                    .color(egui::Color32::WHITE);
                if ui
                    .add_enabled(
                        enabled,
                        egui::Button::new(label)
                            .fill(theme::TEAL)
                            .corner_radius(egui::CornerRadius::same(8)),
                    )
                    .on_hover_text(l.t(
                        "Rechnet die gewählte Datei mit den aktuellen Einstellungen. Neben das Original wird nichts geschrieben.",
                        "Processes the selected file with the current settings. Nothing is written next to the original.",
                    ))
                    .clicked()
                {
                    self.start_preview(ctx);
                }
            }
        });
        if let Some(j) = &self.preview_job {
            let st = j.progress.state.lock().expect("Mutex");
            let (frac, text) = match st.files.get(&0) {
                Some((done, all, pass)) => (
                    *done as f32 / (*all).max(1) as f32,
                    l.pass(pass).to_string(),
                ),
                None if st.finished > 0 => (
                    1.0,
                    l.t("Wellenform wird erstellt", "Building waveform")
                        .to_string(),
                ),
                None => (0.0, l.t("Starte", "Starting").to_string()),
            };
            drop(st);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().color(theme::TEAL));
                ui.add(
                    egui::ProgressBar::new(frac.min(1.0))
                        .text(format!("{text} …"))
                        .fill(theme::TEAL)
                        .desired_width(280.0),
                );
                if j.cancel.is_cancelled() {
                    ui.label(l.t("wird abgebrochen …", "cancelling …"));
                } else if ui.button(l.t("Abbrechen", "Cancel")).clicked() {
                    j.cancel.cancel();
                }
            });
        }
        if let Some(e) = &self.preview_error {
            ui.colored_label(theme::ERROR, e);
        }
        let Some(p) = &self.preview else {
            return;
        };
        if p.settings != self.settings || self.preview_file.as_ref() != Some(&p.input) {
            ui.colored_label(
                theme::GOLD,
                l.t(
                    "Datei oder Einstellungen geändert: Die Vorschau zeigt noch den alten Stand. „Vorschau berechnen“ aktualisiert sie.",
                    "File or settings changed: the preview still shows the previous state. Click “Calculate preview” to update it.",
                ),
            );
        }
        if self.settings.loudness.mode == LoudnessMode::Album {
            ui.label(
                egui::RichText::new(l.t(
                    "Album-Modus: Die Vorschau normalisiert nur diese eine Datei, der Export alle gemeinsam.",
                    "Album mode: the preview normalizes this one file only, the export all files together.",
                ))
                .weak(),
            );
        }
        // Original auf gleiche Lautheit (nur beim Abhören)
        let match_db = p.match_gain_db();
        self.player
            .set_gain_db(if self.match_loudness { match_db } else { 0.0 }, 0.0);
        let playing = self.player.is_playing();
        let mut toggle = false;
        ui.horizontal_wrapped(|ui| {
            let text = if playing {
                l.t("■ Stopp", "■ Stop")
            } else {
                l.t("▶ Abspielen", "▶ Play")
            };
            toggle = ui
                .add(egui::Button::new(text).min_size(egui::vec2(96.0, 0.0)))
                .on_hover_text(l.t(
                    "Leertaste: Start/Stopp · in die Wellenform klicken: Position setzen",
                    "Space: start/stop · click the waveform to set the position",
                ))
                .clicked();
            let mut src = self.player.source();
            ui.selectable_value(&mut src, Source::A, l.t("A  Original", "A  Original"))
                .on_hover_text(l.t(
                    "Taste A: unbearbeitetes Original",
                    "Key A: unprocessed original",
                ));
            ui.selectable_value(&mut src, Source::B, l.t("B  Bearbeitet", "B  Processed"))
                .on_hover_text(l.t(
                    "Taste B: Ergebnis mit den Einstellungen dieser Vorschau",
                    "Key B: result with the settings of this preview",
                ));
            if src != self.player.source() {
                self.player.set_source(src);
            }
            let t = self.player.position();
            ui.label(
                egui::RichText::new(format!(
                    "{},{} / {}",
                    wave::clock(t),
                    (t.fract() * 10.0).floor() as u32,
                    wave::clock(p.duration)
                ))
                .monospace(),
            );
        });
        ui.checkbox(
            &mut self.match_loudness,
            format!(
                "{} ({:+.1} dB)",
                l.t(
                    "Original auf gleiche Lautheit bringen",
                    "Match the original's loudness"
                ),
                match_db
            ),
        )
        .on_hover_text(l.t(
            "Hebt das Original beim Abhören auf die Lautheit des Ergebnisses an. So klingt B nicht nur deshalb besser, weil es lauter ist.",
            "Raises the original to the loudness of the result while listening, so B doesn't sound better just because it is louder.",
        ));
        let lufs = |v: Option<f64>| v.map_or("–".into(), |v| format!("{v:.1}"));
        ui.label(
            egui::RichText::new(format!(
                "{} {} LUFS → {} {} LUFS · True Peak {} dBTP",
                l.t("Original", "Original"),
                lufs(p.lufs_in),
                l.t("Ergebnis", "Result"),
                lufs(p.lufs_out),
                lufs(p.true_peak_out)
            ))
            .weak(),
        );
        // Ausschnitt; beim Abspielen der Abspielmarke folgen
        let dur = p.duration;
        let mut view = wave::clamp_view(self.view.unwrap_or((0.0, dur)), dur);
        let pos = self.player.position();
        if playing && (pos > view.1 || pos < view.0) {
            let span = view.1 - view.0;
            view = wave::clamp_view((pos - span * 0.05, pos + span * 0.95), dur);
            self.view = Some(view);
        }
        let act = wave::draw(
            ui,
            l,
            p,
            view,
            match self.player.source() {
                Source::A => 0,
                Source::B => 1,
            },
            self.player.has_clip().then_some(pos),
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.view.is_some(), egui::Button::new(l.t("Ganze Datei", "Whole file")).small())
                .clicked()
            {
                self.view = None;
            }
            ui.label(
                egui::RichText::new(l.t(
                    "Zoomen: ⌘/Strg + Mausrad oder Pinch · Verschieben: seitlich wischen oder Leiste ziehen",
                    "Zoom: ⌘/Ctrl + wheel or pinch · Move: swipe sideways or drag the bar",
                ))
                .small()
                .weak(),
            );
        });
        if let Some(v) = act.view {
            self.view = Some(v);
        }
        if let Some(t) = act.seek {
            self.player.seek(t);
        }
        if toggle {
            self.toggle_play();
        }
        if let Some(e) = self.player.error() {
            ui.colored_label(theme::ERROR, e);
        }
        if self.player.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn ui_result(&mut self, ui: &mut egui::Ui) {
        let Some(f) = &self.finished else {
            return;
        };
        let ok = f
            .outcome
            .files
            .iter()
            .filter(|o| matches!(o.status, Status::Ok { .. }))
            .count();
        let err = f.outcome.files.iter().filter(|o| o.is_error()).count();
        let l = self.lang;
        ui.label(format!(
            "{}{ok} ok, {err} {}, {} {} – {:.1} s",
            if f.cancelled {
                l.t("Abgebrochen. ", "Cancelled. ")
            } else {
                ""
            },
            l.t("Fehler", "error(s)"),
            f.outcome.files.len(),
            l.t("gesamt", "total"),
            f.seconds
        ));
        if let Some(a) = &f.outcome.album {
            ui.label(format!(
                "Album: {} {} dB, {} {} LUFS",
                l.t("gemeinsamer Gain", "shared gain"),
                a.gain_db.map_or("–".into(), |g| format!("{g:+.1}")),
                l.t("Ausgabe", "output"),
                a.loudness_out_lufs
                    .map_or("–".into(), |l| format!("{l:.1}"))
            ));
        }
        result_table(ui, l, &f.outcome.files);
        let notes = notes(l, &f.outcome);
        if !notes.is_empty() {
            egui::CollapsingHeader::new(format!("{} ({})", l.t("Hinweise", "Notes"), notes.len()))
                .id_salt("notes")
                .default_open(err > 0)
                .show(ui, |ui| {
                    for n in notes {
                        ui.label(n);
                    }
                });
        }
        let mut msg = None;
        ui.horizontal(|ui| {
            if ui
                .button(l.t("JSON-Report speichern…", "Save JSON report…"))
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("report.json")
                    .save_file()
            {
                let meta = JsonMeta {
                    command: "process",
                    settings: &f.settings,
                    album: f.outcome.album.as_ref(),
                };
                msg = Some(match write_json(&path, &f.outcome.files, meta) {
                    Ok(()) => (
                        false,
                        format!(
                            "{}: {}",
                            l.t("Report gespeichert", "Report saved"),
                            path.display()
                        ),
                    ),
                    Err(e) => (true, format!("{e:#}")),
                });
            }
            if let Some(dir) = &f.folder
                && ui.button(l.t("Ordner öffnen", "Open folder")).clicked()
            {
                open_folder(dir);
            }
        });
        if msg.is_some() {
            self.message = msg;
        }
    }
}

/// Bedienelement für einen Parameter; liefert den neuen Wert bei Änderung.
/// `name`: Beschriftung in der Tabelle, dient Screenreadern als Name des Reglers.
fn param_widget(
    ui: &mut egui::Ui,
    l: Lang,
    p: &ParamSpec,
    v: &toml::Value,
    name: egui::Id,
) -> Option<toml::Value> {
    let help = l.param(p).1;
    match p.kind {
        ParamKind::Bool => {
            let mut b = v.as_bool().unwrap_or(false);
            ui.checkbox(&mut b, "")
                .on_hover_text(help)
                .labelled_by(name)
                .changed()
                .then_some(b.into())
        }
        ParamKind::Float {
            min,
            max,
            unit,
            decimals,
            percent,
        } => {
            let x = v
                .as_float()
                .or_else(|| v.as_integer().map(|i| i as f64))
                .unwrap_or(min);
            let scale = if percent { 100.0 } else { 1.0 };
            let mut shown = x * scale;
            let r = ui
                .add(
                    egui::Slider::new(&mut shown, min * scale..=max * scale)
                        .suffix(format!(" {unit}"))
                        .fixed_decimals(decimals)
                        .clamping(egui::SliderClamping::Always),
                )
                .on_hover_text(help)
                .labelled_by(name);
            r.changed().then(|| {
                let f = 10f64.powi(decimals as i32);
                ((shown * f).round() / f / scale).into()
            })
        }
        ParamKind::Choice(options) => {
            let cur = v.as_str().unwrap_or_default().to_string();
            let mut out = None;
            let text = options
                .iter()
                .find(|(k, _)| *k == cur)
                .map_or(cur.clone(), |(_, label)| l.choice(label).to_string());
            egui::ComboBox::from_id_salt(p.key)
                .selected_text(text)
                .show_ui(ui, |ui| {
                    for (k, label) in options {
                        if ui.selectable_label(cur == *k, l.choice(label)).clicked() && cur != *k {
                            out = Some((*k).into());
                        }
                    }
                })
                .response
                .on_hover_text(help)
                .labelled_by(name);
            out
        }
        ParamKind::IntChoice(options) => {
            let cur = v.as_integer().unwrap_or_default();
            let mut out = None;
            egui::ComboBox::from_id_salt(p.key)
                .selected_text(format!("{cur}×"))
                .show_ui(ui, |ui| {
                    for &o in options {
                        if ui.selectable_label(cur == o, format!("{o}×")).clicked() && cur != o {
                            out = Some(o.into());
                        }
                    }
                })
                .response
                .on_hover_text(help)
                .labelled_by(name);
            out
        }
        ParamKind::FftSize => {
            let cur = v.as_integer().map_or("auto".to_string(), |n| n.to_string());
            let mut out = None;
            egui::ComboBox::from_id_salt(p.key)
                .selected_text(&cur)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(cur == "auto", "auto").clicked() && cur != "auto" {
                        out = Some("auto".into());
                    }
                    for n in [512i64, 1024, 2048, 4096, 8192] {
                        let s = n.to_string();
                        if ui.selectable_label(cur == s, &s).clicked() && cur != s {
                            out = Some(n.into());
                        }
                    }
                })
                .response
                .on_hover_text(help)
                .labelled_by(name);
            out
        }
    }
}

fn fmt(v: Option<f64>) -> String {
    v.map_or("–".into(), |v| format!("{v:.1}"))
}

fn result_table(ui: &mut egui::Ui, l: Lang, files: &[FileOutcome]) {
    egui::ScrollArea::horizontal()
        .id_salt("result")
        .show(ui, |ui| {
            egui::Grid::new("result-grid")
                .striped(true)
                .num_columns(11)
                .spacing([14.0, 4.0])
                .show(ui, |ui| {
                    let heads: [(&str, &str, &str); 11] = [
                        (l.t("Datei", "File"), "", ""),
                        ("Status", "", ""),
                        (l.t("Ein LUFS", "In LUFS"), "", ""),
                        (l.t("Ein dBTP", "In dBTP"), "", ""),
                        (
                            l.t("Kn", "Kn"),
                            "erkannte Knackser/Griffgeräusche",
                            "detected knocks/handling noise",
                        ),
                        (
                            "Leveler",
                            "Gain-Bereich des Levelers in Sprache (dB)",
                            "leveler gain range in speech (dB)",
                        ),
                        (l.t("Aus LUFS", "Out LUFS"), "", ""),
                        (l.t("Aus dBTP", "Out dBTP"), "", ""),
                        (
                            "Gain",
                            "Normalisierungs-Gain (dB)",
                            "normalization gain (dB)",
                        ),
                        (
                            l.t("Kmp", "Cmp"),
                            "größte Absenkung durch den Kompressor (dB)",
                            "largest compressor gain reduction (dB)",
                        ),
                        (
                            "Lim",
                            "größte Absenkung durch den Limiter (dB)",
                            "largest limiter gain reduction (dB)",
                        ),
                    ];
                    for (h, de, en) in heads {
                        let r = ui.strong(h);
                        if !de.is_empty() {
                            r.on_hover_text(if l == Lang::De { de } else { en });
                        }
                    }
                    ui.end_row();
                    for o in files {
                        let name = Path::new(&o.display)
                            .file_name()
                            .map_or_else(|| o.display.clone(), |n| n.to_string_lossy().into());
                        ui.label(name).on_hover_text(&o.display);
                        match &o.status {
                            Status::Ok { report: r } => {
                                ui.label("ok");
                                ui.label(fmt(r.loudness_in.integrated_lufs));
                                ui.label(fmt(r.loudness_in.true_peak_dbtp));
                                ui.label(
                                    r.knock
                                        .as_ref()
                                        .map_or("–".into(), |k| k.regions.to_string()),
                                );
                                ui.label(r.leveler.as_ref().map_or("–".into(), |l| {
                                    if l.phrases == 0 {
                                        "–".into()
                                    } else {
                                        format!("{:+.0}…{:+.0}", l.gain_min_db, l.gain_max_db)
                                    }
                                }));
                                let out = r.loudness_out;
                                ui.label(fmt(out.and_then(|o| o.integrated_lufs)));
                                ui.label(fmt(out.and_then(|o| o.true_peak_dbtp)));
                                ui.label(
                                    r.normalization_gain_db
                                        .map_or("–".into(), |g| format!("{g:+.1}")),
                                );
                                ui.label(fmt(r
                                    .compressor
                                    .as_ref()
                                    .map(|c| c.max_gain_reduction_db)));
                                ui.label(fmt(r.limiter.as_ref().map(|l| l.max_gain_reduction_db)));
                            }
                            Status::Skipped { .. } => {
                                ui.label(l.t("übersprungen", "skipped"));
                            }
                            Status::Cancelled => {
                                ui.label(l.t("abgebrochen", "cancelled"));
                            }
                            Status::Error { .. } => {
                                ui.colored_label(theme::ERROR, l.t("FEHLER", "ERROR"));
                            }
                        }
                        ui.end_row();
                    }
                });
        });
}

fn notes(l: Lang, o: &Outcome) -> Vec<String> {
    let mut n = Vec::new();
    if let Some(a) = &o.album {
        n.extend(a.warnings.iter().map(|w| format!("Album: {w}")));
    }
    for f in &o.files {
        match &f.status {
            Status::Ok { report } => {
                n.extend(
                    report
                        .warnings
                        .iter()
                        .map(|w| format!("{}: {w}", f.display)),
                );
                if let Some(g) = &report.gate {
                    n.push(match l {
                        Lang::De => format!(
                            "{}: Pausen um {:.1} dB abgesenkt (Ziel {:.0} dBFS)",
                            f.display, g.attenuation_db, g.floor_dbfs
                        ),
                        Lang::En => format!(
                            "{}: pauses lowered by {:.1} dB (target {:.0} dBFS)",
                            f.display, g.attenuation_db, g.floor_dbfs
                        ),
                    });
                }
            }
            Status::Error { message } => n.push(format!("{}: {message}", f.display)),
            _ => {}
        }
    }
    n
}

fn open_folder(dir: &Path) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd).arg(dir).spawn();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.poll_preview();
        self.player.tick();
        self.fit_to_screen(&ctx);
        // Tasten der Vorschau, solange kein Eingabefeld den Fokus hat
        if self.preview.is_some() && ctx.memory(|m| m.focused().is_none()) {
            let (space, a, b) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::A),
                    i.key_pressed(egui::Key::B),
                )
            });
            if space {
                self.toggle_play();
            }
            if a {
                self.player.set_source(Source::A);
            }
            if b {
                self.player.set_source(Source::B);
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() && self.running.is_none() {
            self.add_inputs(dropped);
        }
        let busy = self.running.is_some();
        let bar = egui::Frame::side_top_panel(ui.style())
            .fill(theme::BAR)
            .stroke(egui::Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.35)));
        egui::Panel::bottom("run")
            .min_size(56.0)
            .frame(bar)
            .show(ui, |ui| {
                ui.add_space(6.0);
                self.ui_run(ui, &ctx);
                ui.add_space(6.0);
            });
        egui::Panel::top("top").show(ui, |ui| {
            let l = self.lang;
            ui.horizontal(|ui| {
                // Kopfzeile nach FRAMEWORK.md §6: Icon 56 pt, fetter Titel 28 pt mit
                // Version daneben, Untertitel in eigener Zeile darunter.
                // Das 1024-px-Original wird einmal exakt auf die Bildschirmpixel
                // verkleinert und 1:1 mit „nächstes Pixel“ angezeigt – weder
                // GPU-Skalierung noch Mipmaps; linear gefiltert verwischte eine
                // Bruchteil-Position das Icon.
                const ICON_PT: f32 = 56.0;
                let ppp = ui.ctx().pixels_per_point();
                if self.logo.as_ref().is_none_or(|(p, _)| *p != ppp) {
                    let px = (ICON_PT * ppp).round().max(1.0) as usize;
                    let img = crate::header::icon_image(px);
                    self.logo = Some((
                        ppp,
                        ui.ctx()
                            .load_texture("app-icon", img, egui::TextureOptions::NEAREST),
                    ));
                }
                if let Some((_, tex)) = self.logo.as_ref() {
                    ui.add(egui::Image::new(tex).fit_to_exact_size(tex.size_vec2() / ppp));
                }
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.horizontal(|ui| {
                        crate::header::bold_text(ui, APP_NAME, 28.0, theme::ACCENT);
                        // Programmversion, klein neben dem Namen
                        ui.label(egui::RichText::new(format!("v{VERSION}")).small().weak())
                            .on_hover_text(l.t("Programmversion", "Program version"));
                    });
                    ui.label(
                        egui::RichText::new(
                            l.t("Intelligenter Sprachausgleich", "Smart Voice Leveling"),
                        )
                        .size(15.0)
                        .strong()
                        .color(theme::TEAL),
                    )
                    .on_hover_text(l.t(
                        "Smart Voice Leveling: Die ganze Aufnahme wird zuerst analysiert – \
                         Sprache oder Pause, Rauschprofil, Lautheit. Daraus entsteht eine \
                         vorausschauende Pegelkurve, die leise und laute Stimmen angleicht, \
                         ohne Pausen und Rauschen hochzuziehen. Danach Rauschreduktion, \
                         Lautheit auf Ziel (LUFS) und True-Peak-Limiter.",
                        "Smart Voice Leveling: the whole recording is analysed first – \
                         speech or pause, noise profile, loudness. From that comes a \
                         look-ahead gain curve that evens out quiet and loud voices \
                         without pumping up pauses and noise. Then noise reduction, \
                         loudness on target (LUFS) and a true-peak limiter.",
                    ));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Deutsche Seite unter /de/, englische unter der Wurzel.
                    let url = match l {
                        Lang::De => format!("{WEBSITE}de/"),
                        Lang::En => WEBSITE.to_string(),
                    };
                    ui.hyperlink_to(egui::RichText::new("Website").color(theme::ACCENT), &url)
                        .on_hover_text(&url);
                    ui.separator();
                    let flags = self.flags.get_or_insert_with(|| {
                        let opts = egui::TextureOptions::LINEAR;
                        [
                            ui.ctx().load_texture(
                                "flag-de",
                                crate::flags::image(Lang::De, 36),
                                opts,
                            ),
                            ui.ctx().load_texture(
                                "flag-en",
                                crate::flags::image(Lang::En, 36),
                                opts,
                            ),
                        ]
                    });
                    for (lang, label, tip, tex) in [
                        (Lang::De, "DE", "Deutsch", &flags[0]),
                        (Lang::En, "EN", "English", &flags[1]),
                    ] {
                        let h = 12.0;
                        let img = egui::Image::new(tex)
                            .fit_to_exact_size(egui::vec2(h * crate::flags::aspect(lang), h))
                            .corner_radius(2.0);
                        if ui
                            .add(egui::Button::selectable(self.lang == lang, (img, label)))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            self.lang = lang;
                        }
                    }
                });
            });
        });
        self.ui_confirm(&ctx);
        let l = self.lang;
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    section(ui, "1", l.t("Eingabe", "Input"));
                    self.ui_input(ui);
                    ui.separator();
                    section(ui, "2", l.t("Einstellungen", "Settings"));
                    self.ui_presets(ui);
                    ui.add_space(4.0);
                    self.ui_settings(ui);
                });
                ui.separator();
                section(ui, "3", l.t("Vorschau", "Preview"));
                self.ui_preview(ui, &ctx);
                if self.finished.is_some() {
                    ui.separator();
                    section(ui, "4", l.t("Ergebnis", "Result"));
                    self.ui_result(ui);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;

    fn collect(s: &egui::Shape, v: &mut Vec<(String, egui::Pos2)>) {
        match s {
            egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.pos)),
            egui::Shape::Vec(list) => list.iter().for_each(|s| collect(s, v)),
            _ => {}
        }
    }

    /// Einen Frame rendern; liefert alle Texte mit Position.
    fn frame(
        ctx: &egui::Context,
        app: &mut App,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(960.0, 820.0),
            )),
            events,
            ..Default::default()
        };
        let mut f = eframe::Frame::_new_kittest();
        let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut f));
        // Kein Renderer im Test: Textur-Updates verwerfen.
        out.textures_delta.clear();
        let mut v = Vec::new();
        for cs in &out.shapes {
            collect(&cs.shape, &mut v);
        }
        v
    }

    #[test]
    fn export_click_shows_status_and_hides_button() {
        let dir = tiu_audio_leveler_testkit::temp_dir("gui-click");
        let wav = dir.join("a.wav");
        tiu_audio_leveler_testkit::write_wav(
            &wav,
            48_000,
            tiu_audio_leveler_io::SampleFormat::Int24,
            &tiu_audio_leveler_testkit::speechlike(48_000, 2, -28.0, 30.0, 4),
        );
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        app.lang = Lang::De;
        app.add_inputs([wav.clone()]);
        frame(&ctx, &mut app, vec![]);
        let t = frame(&ctx, &mut app, vec![]);
        let (_, pos) = t
            .iter()
            .find(|(s, _)| s.contains("Exportieren"))
            .expect("Button")
            .clone();
        let p = pos + egui::vec2(5.0, 5.0);
        let press = |pressed| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&ctx, &mut app, vec![egui::Event::PointerMoved(p)]);
        frame(&ctx, &mut app, vec![press(true)]);
        frame(&ctx, &mut app, vec![press(false)]);
        assert!(app.running.is_some(), "nicht gestartet: {:?}", app.message);
        let t = frame(&ctx, &mut app, vec![]);
        let all: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
        assert!(all.iter().any(|s| s.contains("in Arbeit")), "{all:?}");
        assert!(!all.iter().any(|s| s.contains("Exportieren")), "{all:?}");
        let t0 = Instant::now();
        while app.finished.is_none() && t0.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            frame(&ctx, &mut app, vec![]);
        }
        let t = frame(&ctx, &mut app, vec![]);
        let all: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
        assert!(all.iter().any(|s| s.contains("Status: fertig")), "{all:?}");
        assert!(dir.join("a-leveled-podcast-stereo.wav").exists());

        // Zweiter Export: Rückfrage, „Überschreiben“ startet.
        let click = |app: &mut App, label: &str| {
            let t = frame(&ctx, app, vec![]);
            let (_, pos) = t
                .iter()
                .find(|(s, _)| s.contains(label))
                .unwrap_or_else(|| panic!("{label} fehlt"))
                .clone();
            let p = pos + egui::vec2(5.0, 5.0);
            let press = |pressed| egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(&ctx, app, vec![egui::Event::PointerMoved(p)]);
            frame(&ctx, app, vec![press(true)]);
            frame(&ctx, app, vec![press(false)]);
        };
        click(&mut app, "Exportieren");
        assert!(app.running.is_none());
        let t = frame(&ctx, &mut app, vec![]);
        assert!(t.iter().any(|(s, _)| s.contains("überschreiben?")));
        click(&mut app, "Überschreiben");
        assert!(app.confirm.is_none() && app.running.is_some());
        app.running.as_ref().unwrap().cancel.cancel();
        while app.finished.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(20));
            frame(&ctx, &mut app, vec![]);
        }
    }

    #[test]
    fn starts_in_english_and_switches_to_german() {
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        assert_eq!(app.lang, Lang::En);
        frame(&ctx, &mut app, vec![]);
        let t = frame(&ctx, &mut app, vec![]);
        let has = |t: &[(String, egui::Pos2)], s: &str| t.iter().any(|(x, _)| x == s);
        assert!(has(&t, "Input") && has(&t, "▶ Export"), "{t:?}");
        assert!(!has(&t, "Eingabe"));
        let (_, pos) = t.iter().find(|(s, _)| s == "DE").expect("DE").clone();
        let p = pos + egui::vec2(3.0, 3.0);
        let press = |pressed| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&ctx, &mut app, vec![egui::Event::PointerMoved(p)]);
        frame(&ctx, &mut app, vec![press(true)]);
        frame(&ctx, &mut app, vec![press(false)]);
        assert_eq!(app.lang, Lang::De);
        let t = frame(&ctx, &mut app, vec![]);
        assert!(has(&t, "Eingabe") && has(&t, "▶ Exportieren"), "{t:?}");
    }
}
