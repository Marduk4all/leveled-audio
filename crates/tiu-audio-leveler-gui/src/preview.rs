//! Vorschau ohne Oberfläche: eine Datei mit denselben Funktionen wie der Export in
//! eine temporäre Datei rechnen, dann Original und Ergebnis zu Spitzenwerten je
//! Spalte verdichten (für die Wellenform). Abgehört wird von der Platte
//! (`tiu_audio_leveler_playback`), daher bleibt die temporäre Datei bestehen, solange
//! die Vorschau angezeigt wird.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tiu_audio_leveler_pipeline::{CancelToken, JobOptions, ProgressSink, Settings, process_file};

/// Zeitauflösung der Wellenform: eine Spalte je 2 ms (fein genug, um beim
/// Hineinzoomen einzelne Silben zu sehen).
pub const COLUMN_S: f64 = 0.002;

/// Temporäre Datei, die beim Verwerfen gelöscht wird.
#[derive(Debug)]
pub struct TempFile(PathBuf);

impl TempFile {
    /// Neuer, eindeutiger Pfad im Temp-Ordner des Systems (Datei existiert noch nicht).
    pub fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        TempFile(std::env::temp_dir().join(format!(
            "tiu-audio-leveler-preview-{}-{n}.wav",
            std::process::id()
        )))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Default for TempFile {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Verdichtete Wellenform: je Spalte kleinster und größter Wert der Kanalsumme
/// (Mittelwert der Kanäle, mit Vorzeichen) und der Effektivwert (RMS).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wave {
    pub min: Vec<f32>,
    pub max: Vec<f32>,
    pub rms: Vec<f32>,
}

impl Wave {
    pub fn len(&self) -> usize {
        self.max.len()
    }

    pub fn is_empty(&self) -> bool {
        self.max.is_empty()
    }

    /// Halbe Auflösung: je zwei Spalten zusammengefasst.
    fn halve(&self) -> Wave {
        let n = self.len().div_ceil(2);
        let mut w = Wave {
            min: Vec::with_capacity(n),
            max: Vec::with_capacity(n),
            rms: Vec::with_capacity(n),
        };
        for k in 0..n {
            let (a, b) = (2 * k, (2 * k + 1).min(self.len() - 1));
            w.min.push(self.min[a].min(self.min[b]));
            w.max.push(self.max[a].max(self.max[b]));
            w.rms
                .push(((self.rms[a].powi(2) + self.rms[b].powi(2)) / 2.0).sqrt());
        }
        w
    }

    /// Stufen für schnelles Zeichnen: Stufe `k` hat Spalten von `2^k` Grundspalten.
    pub fn pyramid(self) -> Vec<Wave> {
        let mut v = vec![self];
        while v.last().is_some_and(|w| w.len() > 64) {
            let next = v.last().expect("nicht leer").halve();
            v.push(next);
        }
        v
    }
}

/// Ergebnis einer Vorschau.
#[derive(Debug, Clone)]
pub struct Preview {
    pub input: PathBuf,
    /// Einstellungen, mit denen gerechnet wurde (für „Vorschau veraltet“).
    pub settings: Settings,
    pub duration: f64,
    /// Dauer einer Grundspalte (s).
    pub column_s: f64,
    /// Wellenformen [Original, Ergebnis], jeweils als Stufen (`Wave::pyramid`).
    pub waves: Arc<[Vec<Wave>; 2]>,
    pub lufs_in: Option<f64>,
    pub lufs_out: Option<f64>,
    pub true_peak_out: Option<f64>,
    /// Bearbeitete Fassung (temporär).
    pub output: Arc<TempFile>,
}

impl Preview {
    /// Grundspalte zum Zeitpunkt `t`.
    pub fn col(&self, t: f64) -> usize {
        ((t.max(0.0) / self.column_s) as usize).min(self.waves[1][0].len().saturating_sub(1))
    }

    /// Spitzenpegel (Betrag) der Fassung `k` zum Zeitpunkt `t`.
    pub fn peak_at(&self, k: usize, t: f64) -> f32 {
        let w = &self.waves[k][0];
        let c = self.col(t);
        match (w.min.get(c), w.max.get(c)) {
            (Some(a), Some(b)) => a.abs().max(b.abs()),
            _ => 0.0,
        }
    }

    /// Verstärkung (dB), die das Original auf die Lautheit des Ergebnisses bringt.
    pub fn match_gain_db(&self) -> f64 {
        match (self.lufs_in, self.lufs_out) {
            (Some(a), Some(b)) => (b - a).clamp(-40.0, 40.0),
            _ => 0.0,
        }
    }
}

/// Wellenform einer Datei je Spalte von `col_frames` Frames.
fn wave(path: &Path, col_frames: usize, cancel: &CancelToken) -> Result<Wave, String> {
    let mut src = tiu_audio_leveler_io::open_source(path).map_err(|e| e.to_string())?;
    let ch = src.spec().channels.max(1) as usize;
    let mut buf = vec![Vec::new(); ch];
    let cols = (src.total_frames() as usize).div_ceil(col_frames);
    let mut w = Wave {
        min: Vec::with_capacity(cols),
        max: Vec::with_capacity(cols),
        rms: Vec::with_capacity(cols),
    };
    let (mut lo, mut hi, mut sq, mut fill) = (0.0f32, 0.0f32, 0.0f64, 0usize);
    let scale = 1.0 / ch as f32;
    let mut push = |lo: f32, hi: f32, sq: f64, fill: usize| {
        w.min.push(lo);
        w.max.push(hi);
        w.rms.push((sq / fill as f64).sqrt() as f32);
    };
    loop {
        if cancel.is_cancelled() {
            return Err("abgebrochen".into());
        }
        let n = src.read(&mut buf, 65_536).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        for i in 0..n {
            let v = buf.iter().map(|c| c[i]).sum::<f32>() * scale;
            lo = lo.min(v);
            hi = hi.max(v);
            sq += (v * v) as f64;
            fill += 1;
            if fill == col_frames {
                push(lo, hi, sq, fill);
                (lo, hi, sq, fill) = (0.0, 0.0, 0.0, 0);
            }
        }
    }
    if fill > 0 {
        push(lo, hi, sq, fill);
    }
    Ok(w)
}

/// Rechnet die Vorschau (blockierend; die App ruft das in einem Hintergrund-Thread auf).
pub fn compute(
    input: &Path,
    settings: &Settings,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<Preview, String> {
    let tmp = TempFile::new();
    let report = process_file(
        input,
        tmp.path(),
        settings,
        &JobOptions::default(),
        0,
        progress,
        cancel,
    )
    .map_err(|e| e.to_string())?;
    let rate = report.input.sample_rate.max(1);
    let col_frames = ((rate as f64 * COLUMN_S).round() as usize).max(1);
    let a = wave(input, col_frames, cancel)?.pyramid();
    let b = wave(tmp.path(), col_frames, cancel)?.pyramid();
    Ok(Preview {
        input: input.to_path_buf(),
        settings: settings.clone(),
        duration: report.input.duration_s,
        column_s: col_frames as f64 / rate as f64,
        waves: Arc::new([a, b]),
        lufs_in: report.loudness_in.integrated_lufs,
        lufs_out: report.loudness_out.as_ref().and_then(|l| l.integrated_lufs),
        true_peak_out: report.loudness_out.as_ref().and_then(|l| l.true_peak_dbtp),
        output: Arc::new(tmp),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiu_audio_leveler_pipeline::NoProgress;

    #[test]
    fn preview_levels_and_cleans_up() {
        let dir = tiu_audio_leveler_testkit::temp_dir("gui-preview");
        let wav = dir.join("a.wav");
        // leise Sprache (−38 dBFS), 6 s
        tiu_audio_leveler_testkit::write_wav(
            &wav,
            48_000,
            tiu_audio_leveler_io::SampleFormat::Int24,
            &tiu_audio_leveler_testkit::speechlike(48_000, 2, -38.0, 6.0, 7),
        );
        let s = Settings::default();
        let p = compute(&wav, &s, &NoProgress, &CancelToken::new()).unwrap();
        assert!((p.duration - 6.0).abs() < 1e-6);
        assert_eq!(p.waves[0][0].len(), 3000);
        assert_eq!(p.waves[1][0].len(), 3000);
        let max = |w: &Wave| w.max.iter().copied().fold(0.0f32, f32::max);
        assert!(
            max(&p.waves[1][0]) > max(&p.waves[0][0]) * 2.0,
            "Ergebnis lauter"
        );
        let w = &p.waves[1][0];
        assert!(
            (0..w.len()).all(|i| w.min[i] <= w.rms[i].max(0.0) + w.max[i].abs()
                && w.rms[i] <= w.max[i].max(-w.min[i]) + 1e-6)
        );
        // Stufen: halbe Länge, gleiche Spitze
        assert_eq!(p.waves[1][1].len(), 1500);
        assert_eq!(max(&p.waves[1][1]), max(&p.waves[1][0]));
        assert!(p.waves[1].last().unwrap().len() <= 64);
        assert!(
            p.match_gain_db() > 6.0,
            "{:?} → {:?}",
            p.lufs_in,
            p.lufs_out
        );
        assert_eq!(p.col(3.0), 1500);
        assert_eq!(p.col(99.0), 2999);
        assert!(p.peak_at(1, 3.0) >= 0.0);
        let out = p.output.path().to_path_buf();
        assert!(out.exists());
        drop(p);
        assert!(!out.exists(), "temporäre Datei gelöscht");
    }

    #[test]
    fn cancelled_preview_is_an_error() {
        let dir = tiu_audio_leveler_testkit::temp_dir("gui-preview-cancel");
        let wav = dir.join("a.wav");
        tiu_audio_leveler_testkit::write_wav(
            &wav,
            48_000,
            tiu_audio_leveler_io::SampleFormat::Int24,
            &tiu_audio_leveler_testkit::speechlike(48_000, 1, -30.0, 3.0, 3),
        );
        let c = CancelToken::new();
        c.cancel();
        let e = compute(&wav, &Settings::default(), &NoProgress, &c).unwrap_err();
        assert!(!e.is_empty());
    }
}
