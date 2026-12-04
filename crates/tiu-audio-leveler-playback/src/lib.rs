//! A/B-Abhören zweier gleich langer Aufnahmen (Original und Ergebnis) ohne fremde Crates.
//!
//! Die Systemanbindung stammt aus TIU Audio Ducker:
//! - macOS: `macos` – AudioUnit „Default Output“ (AudioToolbox, Systemframework).
//! - Windows: `windows` – WASAPI Shared Mode über COM (ole32, Systembibliothek).
//! - Linux: `alsa` – libasound.so.2, zur Laufzeit geladen; fehlt sie, gibt es eine
//!   Fehlermeldung statt eines Startabbruchs.
//!
//! Anders als dort liegt das Audio nicht im Speicher: Podcasts sind oft eine Stunde
//! lang, zwei Fassungen als `f32` wären weit über ein Gigabyte. Ein eigener Thread
//! (`Feeder`) liest beide Dateien blockweise im Gleichschritt und hält etwa eine
//! Sekunde im Voraus bereit. So kann jederzeit ohne Lücke zwischen A und B
//! umgeschaltet werden.
//!
//! Ausgegeben wird immer Stereo, `f32`, in der Abtastrate der Dateien; die Umrechnung
//! auf die Geräterate übernimmt das System. Die Systemanbindung ruft nur
//! [`Shared::render`] auf; alles Übrige (Puffer, Position, Blenden) ist ohne Gerät
//! testbar.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tiu_audio_leveler_io::AudioSource;

#[cfg(unix)]
mod alsa;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// Länge der Blenden bei Start, Stopp, Sprung und Quellenwechsel (Frames, ≈ 5 ms).
const RAMP: f32 = 256.0;
/// Frames je Lesevorgang des Feeders.
const CHUNK: usize = 4096;

/// Was abgespielt wird.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// Original.
    #[default]
    A,
    /// Bearbeitete Fassung.
    B,
}

impl Source {
    fn idx(self) -> usize {
        match self {
            Source::A => 0,
            Source::B => 1,
        }
    }
}

/// Zwei Aufnahmen gleicher Abtastrate, die im Gleichschritt gelesen werden.
pub struct Clip {
    rate: u32,
    frames: usize,
    sources: [Box<dyn AudioSource>; 2],
}

impl std::fmt::Debug for Clip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Clip({} Hz, {} Frames)", self.rate, self.frames)
    }
}

impl Clip {
    /// Öffnet Original (`a`) und Ergebnis (`b`).
    pub fn open(a: &Path, b: &Path) -> Result<Self, String> {
        let open = |p: &Path| {
            tiu_audio_leveler_io::open_source(p).map_err(|e| format!("{}: {e}", p.display()))
        };
        Self::new(open(a)?, open(b)?)
    }

    /// Aus zwei Quellen (auch im Speicher, für Tests).
    pub fn new(a: Box<dyn AudioSource>, b: Box<dyn AudioSource>) -> Result<Self, String> {
        let (ra, rb) = (a.spec().sample_rate, b.spec().sample_rate);
        if ra != rb {
            return Err(format!("unterschiedliche Abtastraten ({ra} / {rb} Hz)"));
        }
        let frames = a.total_frames().max(b.total_frames()) as usize;
        Ok(Self {
            rate: ra,
            frames,
            sources: [a, b],
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn duration(&self) -> f64 {
        self.frames as f64 / self.rate as f64
    }
}

/// Ein Frame beider Quellen, jeweils Stereo.
type Pair = [[f32; 2]; 2];

#[derive(Default)]
struct State {
    /// Abtastrate und Länge des aktuellen Clips.
    info: Option<(u32, usize)>,
    pos: usize,
    playing: bool,
    stopping: bool,
    /// Lautstärke-Rampe für Start/Stopp (0…1).
    ramp: f32,
    source: Source,
    previous: Source,
    /// Überblendung von `previous` zu `source` (0…1).
    xfade: f32,
    /// Verstärkung je Quelle (linear), z. B. Original auf gleiche Lautheit.
    gain: [f32; 2],
    /// Vorgelesene Frames ab `pos`.
    buf: VecDeque<Pair>,
    /// Zählt Sprünge; der Feeder verwirft Blöcke aus einer älteren Generation.
    generation: u64,
    /// Letzter Lesefehler des Feeders.
    error: Option<String>,
}

impl State {
    fn reset_buffer(&mut self) {
        self.buf.clear();
        self.generation += 1;
    }
}

/// Zustand, den Oberfläche, Feeder und Audio-Thread teilen.
pub struct Shared(Mutex<State>);

impl Default for Shared {
    fn default() -> Self {
        Shared(Mutex::new(State {
            gain: [1.0; 2],
            xfade: 1.0,
            ..Default::default()
        }))
    }
}

impl Shared {
    fn lock(&self) -> Option<std::sync::MutexGuard<'_, State>> {
        self.0.lock().ok()
    }

    /// Füllt `out` (Stereo, verschachtelt) – wird von der Systemausgabe aufgerufen.
    /// Fehlen vorgelesene Daten (Platte zu langsam), bleibt es still und die Position
    /// steht, statt zu springen.
    pub fn render(&self, out: &mut [f32]) {
        out.fill(0.0);
        let Some(mut st) = self.lock() else {
            return;
        };
        let st = &mut *st;
        let Some((_, frames)) = st.info else {
            st.playing = false;
            return;
        };
        if !st.playing {
            return;
        }
        let step = 1.0 / RAMP;
        for o in out.as_chunks_mut::<2>().0 {
            if st.pos >= frames {
                st.playing = false;
                st.stopping = false;
                break;
            }
            if st.stopping {
                st.ramp -= step;
                if st.ramp <= 0.0 {
                    st.ramp = 0.0;
                    st.playing = false;
                    st.stopping = false;
                    break;
                }
            }
            let Some(pair) = st.buf.pop_front() else {
                break;
            };
            if !st.stopping {
                st.ramp = (st.ramp + step).min(1.0);
            }
            let (s, g) = (st.source.idx(), st.gain);
            let mut f = [pair[s][0] * g[s], pair[s][1] * g[s]];
            if st.xfade < 1.0 {
                let p = st.previous.idx();
                let x = st.xfade;
                f = [
                    f[0] * x + pair[p][0] * g[p] * (1.0 - x),
                    f[1] * x + pair[p][1] * g[p] * (1.0 - x),
                ];
                st.xfade = (st.xfade + step).min(1.0);
            }
            o[0] = (f[0] * st.ramp).clamp(-1.0, 1.0);
            o[1] = (f[1] * st.ramp).clamp(-1.0, 1.0);
            st.pos += 1;
        }
    }
}

/// Liest beide Quellen in den gemeinsamen Puffer.
struct Feeder {
    clip: Clip,
    /// Nächster Frame, den die jeweilige Quelle ohne Sprung liefern würde.
    next: [u64; 2],
    scratch: [Vec<Vec<f32>>; 2],
}

impl Feeder {
    fn new(clip: Clip) -> Self {
        let scratch =
            [0, 1].map(|i| vec![Vec::new(); clip.sources[i].spec().channels.max(1) as usize]);
        Feeder {
            clip,
            next: [0; 2],
            scratch,
        }
    }

    /// Liest einen Block, falls nötig. `Ok(true)`: es wurde gelesen.
    fn fill(&mut self, shared: &Shared) -> Result<bool, String> {
        let ahead = self.clip.rate as usize; // ≈ 1 s
        let (at, generation, want) = {
            let Some(st) = shared.lock() else {
                return Ok(false);
            };
            let at = st.pos + st.buf.len();
            if st.buf.len() >= ahead || at >= self.clip.frames {
                return Ok(false);
            }
            (at, st.generation, CHUNK.min(self.clip.frames - at))
        };
        let mut block: Vec<Pair> = vec![[[0.0; 2]; 2]; want];
        for i in 0..2 {
            let src = &mut self.clip.sources[i];
            if self.next[i] != at as u64 {
                if (at as u64) < src.total_frames() {
                    src.seek(at as u64).map_err(|e| e.to_string())?;
                }
                self.next[i] = at as u64;
            }
            let out = &mut self.scratch[i];
            let n = if self.next[i] < src.total_frames() {
                src.read(out, want).map_err(|e| e.to_string())?
            } else {
                0
            };
            self.next[i] += n as u64;
            let last = out.len() - 1;
            for (k, f) in block.iter_mut().take(n).enumerate() {
                f[i] = [out[0][k], out[1.min(last)][k]];
            }
        }
        if let Some(mut st) = shared.lock()
            && st.generation == generation
            && st.pos + st.buf.len() == at
        {
            st.buf.extend(block);
        }
        Ok(true)
    }
}

struct FeederThread {
    alive: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for FeederThread {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn spawn_feeder(mut feeder: Feeder, shared: Arc<Shared>) -> Option<FeederThread> {
    let alive = Arc::new(AtomicBool::new(true));
    let a = alive.clone();
    let thread = std::thread::Builder::new()
        .name("tiu-audio-leveler-feeder".into())
        .spawn(move || {
            while a.load(Ordering::Relaxed) {
                match feeder.fill(&shared) {
                    Ok(true) => {}
                    Ok(false) => std::thread::sleep(Duration::from_millis(5)),
                    Err(e) => {
                        if let Some(mut st) = shared.lock() {
                            st.error = Some(e);
                            st.playing = false;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })
        .ok()?;
    Some(FeederThread {
        alive,
        thread: Some(thread),
    })
}

/// Systemausgabe, die in einem eigenen Thread `Shared::render` aufruft (Windows, Linux).
#[allow(dead_code)]
struct ThreadStream {
    alive: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ThreadStream {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Startet einen Ausgabe-Thread: `open` richtet das Gerät ein (im Thread), `run` spielt.
#[allow(dead_code)]
fn spawn_stream<D: 'static>(
    shared: Arc<Shared>,
    open: impl FnOnce() -> Result<D, String> + Send + 'static,
    run: impl FnOnce(D, &Shared, &AtomicBool) + Send + 'static,
) -> Result<ThreadStream, String> {
    let alive = Arc::new(AtomicBool::new(true));
    let a = alive.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("tiu-audio-leveler-playback".into())
        .spawn(move || match open() {
            Ok(dev) => {
                let _ = tx.send(Ok(()));
                run(dev, &shared, &a);
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        })
        .map_err(|e| e.to_string())?;
    match rx.recv() {
        Ok(Ok(())) => Ok(ThreadStream {
            alive,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err("Ausgabe-Thread beendet".into()),
    }
}

/// Offene Systemausgabe; schließt beim Verwerfen.
trait Stream {}
#[allow(dead_code)]
impl Stream for ThreadStream {}

fn open_stream(rate: u32, shared: Arc<Shared>) -> Result<Box<dyn Stream>, String> {
    #[cfg(target_os = "macos")]
    return macos::open(rate, shared).map(|s| Box::new(s) as Box<dyn Stream>);
    #[cfg(windows)]
    return windows::open(rate, shared).map(|s| Box::new(s) as Box<dyn Stream>);
    #[cfg(all(unix, not(target_os = "macos")))]
    return alsa::open(rate, shared).map(|s| Box::new(s) as Box<dyn Stream>);
    #[allow(unreachable_code)]
    {
        let _ = (rate, shared);
        Err("keine Audioausgabe für dieses System".into())
    }
}

/// Wiedergabe für die Oberfläche. Das Gerät ist nur während des Abspielens geöffnet.
#[derive(Default)]
pub struct Player {
    shared: Arc<Shared>,
    stream: Option<(u32, Box<dyn Stream>)>,
    feeder: Option<FeederThread>,
}

impl Player {
    /// Neuer Clip (oder keiner). Wiedergabe stoppt, die Position beginnt bei 0.
    pub fn set_clip(&mut self, clip: Option<Clip>) {
        self.feeder = None;
        self.install(clip.as_ref().map(|c| (c.rate, c.frames)));
        if let Some(c) = clip {
            self.feeder = spawn_feeder(Feeder::new(c), self.shared.clone());
        }
    }

    fn install(&mut self, info: Option<(u32, usize)>) {
        if let Some(mut st) = self.shared.lock() {
            st.info = info;
            st.playing = false;
            st.stopping = false;
            st.pos = 0;
            st.error = None;
            st.reset_buffer();
        }
        self.stream = None;
    }

    pub fn has_clip(&self) -> bool {
        self.shared.lock().is_some_and(|s| s.info.is_some())
    }

    /// Startet an der aktuellen Position (am Ende: von vorn).
    pub fn play(&mut self) -> Result<(), String> {
        let rate = {
            let Some(mut st) = self.shared.lock() else {
                return Err("Wiedergabe blockiert".into());
            };
            let Some((rate, frames)) = st.info else {
                return Ok(());
            };
            if st.pos >= frames {
                st.pos = 0;
                st.reset_buffer();
            }
            if !st.playing {
                st.ramp = 0.0;
            }
            st.playing = true;
            st.stopping = false;
            st.xfade = 1.0;
            st.error = None;
            rate
        };
        if self.stream.as_ref().is_none_or(|(r, _)| *r != rate) {
            self.stream = None;
            match open_stream(rate, self.shared.clone()) {
                Ok(s) => self.stream = Some((rate, s)),
                Err(e) => {
                    if let Some(mut st) = self.shared.lock() {
                        st.playing = false;
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Hält an (mit kurzer Ausblendung); die Position bleibt.
    pub fn stop(&mut self) {
        if let Some(mut st) = self.shared.lock()
            && st.playing
        {
            st.stopping = true;
        }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.lock().is_some_and(|s| s.playing)
    }

    /// Position in Sekunden.
    pub fn position(&self) -> f64 {
        self.shared
            .lock()
            .and_then(|s| s.info.map(|(r, _)| s.pos as f64 / r as f64))
            .unwrap_or(0.0)
    }

    pub fn seek(&mut self, t: f64) {
        if let Some(mut st) = self.shared.lock()
            && let Some((rate, frames)) = st.info
        {
            let p = ((t.max(0.0) * rate as f64) as usize).min(frames);
            if p == st.pos {
                return;
            }
            if st.playing {
                // kurz einblenden statt springen
                st.ramp = 0.0;
                st.stopping = false;
            }
            st.pos = p;
            st.reset_buffer();
        }
    }

    pub fn source(&self) -> Source {
        self.shared.lock().map_or(Source::A, |s| s.source)
    }

    /// Wechselt die Quelle; während der Wiedergabe mit kurzer Überblendung.
    pub fn set_source(&mut self, src: Source) {
        if let Some(mut st) = self.shared.lock()
            && st.source != src
        {
            st.previous = st.source;
            st.source = src;
            st.xfade = if st.playing { 0.0 } else { 1.0 };
        }
    }

    /// Verstärkung je Quelle in dB (A, B).
    pub fn set_gain_db(&mut self, a: f64, b: f64) {
        if let Some(mut st) = self.shared.lock() {
            st.gain = [a, b].map(|g| 10f64.powf(g / 20.0) as f32);
        }
    }

    /// Letzter Lesefehler (z. B. Datei gelöscht).
    pub fn error(&self) -> Option<String> {
        self.shared.lock().and_then(|s| s.error.clone())
    }

    /// Je Bild aufrufen: schließt das Gerät, wenn die Wiedergabe zu Ende ist.
    pub fn tick(&mut self) {
        if self.stream.is_some() && !self.is_playing() {
            self.stream = None;
        }
    }
}

/// Audio im Speicher als [`AudioSource`] (für Tests und Beispiele).
pub struct MemorySource {
    rate: u32,
    channels: Vec<Vec<f32>>,
    pos: usize,
}

impl MemorySource {
    pub fn new(rate: u32, channels: Vec<Vec<f32>>) -> Self {
        Self {
            rate,
            channels,
            pos: 0,
        }
    }
}

impl AudioSource for MemorySource {
    fn spec(&self) -> tiu_audio_leveler_io::AudioSpec {
        tiu_audio_leveler_io::AudioSpec {
            sample_rate: self.rate,
            channels: self.channels.len() as u16,
            format: tiu_audio_leveler_io::SampleFormat::Float32,
        }
    }
    fn total_frames(&self) -> u64 {
        self.channels.first().map_or(0, Vec::len) as u64
    }
    fn read(
        &mut self,
        out: &mut [Vec<f32>],
        max_frames: usize,
    ) -> tiu_audio_leveler_io::Result<usize> {
        let n = max_frames.min(self.total_frames() as usize - self.pos);
        for (o, c) in out.iter_mut().zip(&self.channels) {
            o.clear();
            o.extend_from_slice(&c[self.pos..self.pos + n]);
        }
        self.pos += n;
        Ok(n)
    }
    fn seek(&mut self, frame: u64) -> tiu_audio_leveler_io::Result<()> {
        self.pos = (frame as usize).min(self.total_frames() as usize);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 s bei 1 kHz: A mono 0,1; B stereo (0,4 / −0,4), im zweiten Teil 0,2 / −0,2.
    fn clip() -> Clip {
        let a = MemorySource::new(1000, vec![vec![0.1; 1000]]);
        let b = MemorySource::new(
            1000,
            vec![
                (0..1000).map(|i| if i < 500 { 0.4 } else { 0.2 }).collect(),
                (0..1000)
                    .map(|i| if i < 500 { -0.4 } else { -0.2 })
                    .collect(),
            ],
        );
        Clip::new(Box::new(a), Box::new(b)).unwrap()
    }

    /// Player ohne Feeder-Thread; `feed` füllt den Puffer synchron.
    fn player() -> (Player, Feeder) {
        let mut p = Player::default();
        let c = clip();
        p.install(Some((c.rate, c.frames)));
        (p, Feeder::new(c))
    }

    fn feed(p: &Player, f: &mut Feeder) {
        while f.fill(&p.shared).unwrap() {}
    }

    /// Spielt ohne Gerät: setzt den Zustand wie `play`, ohne die Ausgabe zu öffnen.
    fn start(p: &Player) {
        let mut st = p.shared.lock().unwrap();
        st.playing = true;
        st.xfade = 1.0;
    }

    fn render(p: &Player, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * 2];
        p.shared.render(&mut out);
        out
    }

    #[test]
    fn different_rates_are_rejected() {
        let a = MemorySource::new(1000, vec![vec![0.0; 10]]);
        let b = MemorySource::new(2000, vec![vec![0.0; 10]]);
        assert!(Clip::new(Box::new(a), Box::new(b)).is_err());
    }

    #[test]
    fn silent_until_played_then_fades_in() {
        let (p, mut f) = player();
        feed(&p, &mut f);
        assert!(render(&p, 10).iter().all(|v| *v == 0.0));
        start(&p);
        let out = render(&p, 400);
        assert!(out[0].abs() < 0.01, "Einblendung beginnt leise");
        assert!(
            (out[2 * 300] - 0.1).abs() < 1e-6,
            "A, mono auf beide Seiten"
        );
        assert!((out[2 * 300 + 1] - 0.1).abs() < 1e-6);
        assert!((p.position() - 0.4).abs() < 1e-9);
    }

    #[test]
    fn waits_instead_of_skipping_when_buffer_is_empty() {
        let (p, _f) = player();
        start(&p);
        assert!(render(&p, 100).iter().all(|v| *v == 0.0));
        assert_eq!(p.position(), 0.0, "Position bleibt stehen");
    }

    #[test]
    fn switch_to_b_crossfades_and_keeps_position() {
        let (mut p, mut f) = player();
        feed(&p, &mut f);
        start(&p);
        p.shared.lock().unwrap().ramp = 1.0;
        render(&p, 150);
        p.set_source(Source::B);
        let out = render(&p, 300);
        assert!((out[0] - 0.1).abs() < 0.01, "erst noch A");
        assert!((out[2 * 290] - 0.4).abs() < 1e-6, "nach der Blende B");
        assert!((out[2 * 290 + 1] + 0.4).abs() < 1e-6, "B rechts");
        assert_eq!(p.source(), Source::B);
        assert!((p.position() - 0.45).abs() < 1e-9);
    }

    #[test]
    fn seek_refills_from_new_position() {
        let (mut p, mut f) = player();
        feed(&p, &mut f);
        p.set_source(Source::B);
        p.seek(0.7);
        feed(&p, &mut f);
        start(&p);
        let out = render(&p, 300);
        assert!((out[2 * 299] - 0.2).abs() < 1e-6, "zweiter Teil von B");
    }

    #[test]
    fn gain_applies_per_source() {
        let (mut p, mut f) = player();
        feed(&p, &mut f);
        p.set_gain_db(20.0, 0.0);
        start(&p);
        let out = render(&p, 300);
        assert!((out[2 * 299] - 1.0).abs() < 1e-5, "A +20 dB = 1,0");
    }

    #[test]
    fn stop_fades_out_and_stops_at_end() {
        let (mut p, mut f) = player();
        feed(&p, &mut f);
        start(&p);
        render(&p, 300);
        p.stop();
        let out = render(&p, 400);
        assert!(!p.is_playing());
        assert!(out[2 * 300..].iter().all(|v| *v == 0.0));
        p.seek(0.95);
        feed(&p, &mut f);
        start(&p);
        render(&p, 200);
        assert!(!p.is_playing(), "Ende erreicht");
        assert!((p.position() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn feeder_thread_fills_buffer() {
        let mut p = Player::default();
        p.set_clip(Some(clip()));
        let t0 = std::time::Instant::now();
        while p.shared.lock().unwrap().buf.len() < 1000 && t0.elapsed().as_secs() < 5 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(p.shared.lock().unwrap().buf.len(), 1000);
        p.set_clip(None);
        assert!(!p.has_clip());
    }
}

/// Test am echten Ausgabegerät (spielt 0,5 s leisen Ton):
/// `cargo test -p tiu-audio-leveler-playback -- --ignored`.
#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    #[ignore = "braucht ein Audio-Ausgabegerät"]
    fn plays_on_default_device() {
        let rate = 48_000;
        let tone: Vec<f32> = (0..rate as usize / 2)
            .map(|i| 0.03 * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin())
            .collect();
        let src = || Box::new(MemorySource::new(rate, vec![tone.clone()]));
        let mut p = Player::default();
        p.set_clip(Some(Clip::new(src(), src()).unwrap()));
        std::thread::sleep(Duration::from_millis(100));
        p.play().expect("Ausgabe öffnen");
        std::thread::sleep(Duration::from_millis(250));
        let t = p.position();
        assert!(t > 0.1, "Position läuft nicht: {t}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(!p.is_playing(), "Ende erreicht");
        p.tick();
        p.play().expect("erneut öffnen");
        p.stop();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!p.is_playing());
    }
}
