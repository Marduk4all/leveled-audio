//! Wellenform der Vorschau: Original (A) oben, Ergebnis (B) unten, mit Zoomen,
//! Verschieben, Scrollleiste und Abspielmarke. Zoom- und Zeichenlogik stammen aus
//! TIU Audio Ducker.

use crate::app::theme;
use crate::i18n::Lang;
use crate::preview::Preview;
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, vec2};

/// Kleinster sichtbarer Ausschnitt (s); bei 2 ms je Spalte noch gut aufgelöst.
pub const MIN_SPAN: f64 = 1.0;

/// Begrenzt einen Ausschnitt auf die Länge `dur` (Breite mindestens `MIN_SPAN`).
pub fn clamp_view((a, b): (f64, f64), dur: f64) -> (f64, f64) {
    let span = (b - a).clamp(MIN_SPAN.min(dur), dur.max(1e-3));
    let a = a.clamp(0.0, (dur - span).max(0.0));
    (a, a + span)
}

/// Zoomt um `center` (Faktor > 1: hinein).
pub fn zoom_view(v: (f64, f64), center: f64, factor: f64, dur: f64) -> (f64, f64) {
    let c = center.clamp(v.0, v.1);
    let f = factor.max(1e-3);
    let mut a = c - (c - v.0) / f;
    let mut b = c + (v.1 - c) / f;
    // an der Mindestbreite: Mitte halten statt verschieben
    if b - a < MIN_SPAN.min(dur) {
        let h = MIN_SPAN.min(dur) / 2.0;
        (a, b) = (c - h, c + h);
    }
    clamp_view((a, b), dur)
}

/// Uhrzeit-Format: `m:ss`, ab einer Stunde `h:mm:ss`.
pub fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Was in der Grafik bedient wurde.
#[derive(Default)]
pub struct Action {
    /// Angeklickte Zeit (Abspielposition setzen).
    pub seek: Option<f64>,
    /// Neuer Ausschnitt (gezoomt oder verschoben).
    pub view: Option<(f64, f64)>,
}

fn tag(painter: &egui::Painter, pos: Pos2, text: &str, font: &egui::FontId, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_string(), font.clone(), color);
    let r = Rect::from_min_size(pos, galley.size()).expand2(vec2(4.0, 1.0));
    painter.rect_filled(r, 4.0, Color32::WHITE.gamma_multiply(0.9));
    painter.galley(pos, galley, color);
}

fn db(v: f32) -> String {
    if v <= 1e-6 {
        "−∞".into()
    } else {
        format!("{:.1}", 20.0 * v.log10()).replace('-', "−")
    }
}

/// Zeichnet die Wellenform samt Scrollleiste und wertet Klick, Zoom und Verschieben aus.
/// `active`: 0 = A (Original) wird gehört, 1 = B.
pub fn draw(
    ui: &mut egui::Ui,
    l: Lang,
    p: &Preview,
    view: (f64, f64),
    active: usize,
    playhead: Option<f64>,
) -> Action {
    let (t0, t1) = (view.0, view.1.max(view.0 + 0.01));
    let w = ui.available_width().max(200.0);
    let h = 250.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), egui::Sense::click_and_drag());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::accesskit::Role::Image,
            true,
            l.t(
                "Wellenform: Original oben, Ergebnis unten",
                "Waveform: original at the top, result at the bottom",
            ),
        )
    });
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, Color32::WHITE);
    painter.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.25)),
        egui::StrokeKind::Inside,
    );
    let pad = 10.0;
    let axis = 16.0;
    let top = 12.0;
    let inner = Rect::from_min_max(rect.min + vec2(pad, top), rect.max - vec2(pad, pad + axis));
    let mid = inner.center().y;
    let lanes = [
        Rect::from_min_max(inner.min, Pos2::new(inner.right(), mid - 3.0)),
        Rect::from_min_max(Pos2::new(inner.left(), mid + 3.0), inner.max),
    ];
    let x_of = |t: f64| inner.left() + ((t - t0) / (t1 - t0)) as f32 * inner.width();
    let t_of = |x: f32| t0 + ((x - inner.left()) / inner.width()) as f64 * (t1 - t0);

    // gehörte Spur hervorheben
    painter.rect_filled(
        lanes[active].expand2(vec2(0.0, 2.0)),
        4.0,
        theme::ACCENT.gamma_multiply(0.07),
    );

    // Je Bildschirmpixel: Spitze (min…max, hell) und Effektivwert (RMS, kräftig),
    // aus der passenden Stufe der Wellenform (schnell auch bei Stunden-Dateien).
    let ppp = ui.ctx().pixels_per_point();
    let px = 1.0 / ppp;
    let n_px = ((inner.width() * ppp) as usize).max(1);
    let secs_px = (t1 - t0) / n_px as f64;
    let peak_c = [theme::WAVE_A_PEAK, theme::WAVE_B_PEAK];
    let rms_c = [theme::WAVE_A_RMS, theme::TEAL];
    for (k, lane) in lanes.iter().enumerate() {
        let levels = &p.waves[k];
        let mut lv = 0;
        while lv + 1 < levels.len() && p.column_s * 2f64.powi(lv as i32 + 1) <= secs_px {
            lv += 1;
        }
        let w = &levels[lv];
        let cs = p.column_s * 2f64.powi(lv as i32);
        let cy = lane.center().y;
        let half = lane.height() / 2.0 - 1.0;
        painter.line_segment(
            [Pos2::new(lane.left(), cy), Pos2::new(lane.right(), cy)],
            Stroke::new(px, rms_c[k].gamma_multiply(0.35)),
        );
        for i in 0..n_px {
            let ta = t0 + i as f64 * secs_px;
            let a = (ta / cs) as usize;
            if a >= w.len() {
                break;
            }
            let e = (((ta + secs_px) / cs).ceil() as usize).clamp(a + 1, w.len());
            let (mut lo, mut hi, mut sq) = (0.0f32, 0.0f32, 0.0f32);
            for c in a..e {
                lo = lo.min(w.min[c]);
                hi = hi.max(w.max[c]);
                sq += w.rms[c] * w.rms[c];
            }
            let rms = (sq / (e - a) as f32).sqrt();
            let x = inner.left() + (i as f32 + 0.5) * px;
            let y = |v: f32| cy - v.clamp(-1.0, 1.0) * half;
            painter.line_segment(
                [
                    Pos2::new(x, y(hi).min(cy - px)),
                    Pos2::new(x, y(lo).max(cy + px)),
                ],
                Stroke::new(px, peak_c[k]),
            );
            if rms > 0.0 {
                painter.line_segment(
                    [
                        Pos2::new(x, y(rms.min(hi))),
                        Pos2::new(x, y((-rms).max(lo))),
                    ],
                    Stroke::new(px, rms_c[k]),
                );
            }
        }
    }

    // Beschriftung
    let font = egui::FontId::proportional(11.0);
    let weak = ui.visuals().weak_text_color();
    tag(
        &painter,
        lanes[0].left_top() + vec2(2.0, 0.0),
        l.t("A  Original", "A  Original"),
        &font,
        theme::ACCENT,
    );
    tag(
        &painter,
        lanes[1].left_top() + vec2(2.0, 0.0),
        l.t("B  Bearbeitet", "B  Processed"),
        &font,
        theme::TEAL,
    );
    // Zeitachse
    let dur = t1 - t0;
    let step = [
        0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0,
    ]
    .into_iter()
    .find(|s| dur / s <= 10.0)
    .unwrap_or(1800.0);
    let mut t = (t0 / step).ceil() * step;
    while t <= t1 + 1e-9 {
        let x = x_of(t);
        painter.line_segment(
            [
                Pos2::new(x, inner.bottom()),
                Pos2::new(x, inner.bottom() + 3.0),
            ],
            Stroke::new(1.0, weak),
        );
        let align = if x - inner.left() < 16.0 {
            egui::Align2::LEFT_TOP
        } else if inner.right() - x < 16.0 {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        let label = if step < 1.0 {
            format!(
                "{},{}",
                clock(t),
                ((t.fract() * 10.0).round() as u32).min(9)
            )
        } else {
            clock(t)
        };
        painter.text(
            Pos2::new(x, inner.bottom() + 4.0),
            align,
            label,
            font.clone(),
            weak,
        );
        t += step;
    }
    // Abspielposition
    if let Some(t) = playhead.filter(|t| *t >= t0 && *t <= t1) {
        let x = x_of(t);
        painter.line_segment(
            [
                Pos2::new(x, inner.top() - 4.0),
                Pos2::new(x, inner.bottom()),
            ],
            Stroke::new(2.0, theme::ACCENT),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(x - 5.0, inner.top() - 9.0),
                Pos2::new(x + 5.0, inner.top() - 9.0),
                Pos2::new(x, inner.top() - 3.0),
            ],
            theme::ACCENT,
            Stroke::NONE,
        ));
    }
    let mut act = Action {
        seek: resp
            .interact_pointer_pos()
            .filter(|_| resp.is_pointer_button_down_on() || resp.clicked())
            .map(|pos| t_of(pos.x.clamp(inner.left(), inner.right())).clamp(0.0, p.duration)),
        view: None,
    };
    // Zoom (Pinch, Strg/⌘ + Rad) um die Maus, Verschieben mit seitlichem Scrollen
    if let Some(pos) = resp.hover_pos() {
        let (zoom, dx) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.x));
        let mut v = (t0, t1);
        if (zoom - 1.0).abs() > 1e-4 {
            v = zoom_view(v, t_of(pos.x), zoom as f64, p.duration);
        }
        if dx != 0.0 {
            let shift = -(dx / inner.width()) as f64 * (v.1 - v.0);
            v = clamp_view((v.0 + shift, v.1 + shift), p.duration);
        }
        if v != (t0, t1) {
            act.view = Some(v);
        }
    }
    // Maus: Zeit und Pegel beider Fassungen
    if let Some(pos) = resp.hover_pos()
        && inner.x_range().contains(pos.x)
    {
        painter.line_segment(
            [
                Pos2::new(pos.x, inner.top()),
                Pos2::new(pos.x, inner.bottom()),
            ],
            Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.5)),
        );
        let t = t_of(pos.x);
        resp.on_hover_text(format!(
            "{} · A {} dBFS · B {} dBFS\n{}",
            clock(t) + &format!(",{}", ((t.fract() * 10.0).floor() as u32)),
            db(p.peak_at(0, t)),
            db(p.peak_at(1, t)),
            l.t(
                "Klicken: hier abhören · ⌘/Strg + Rad oder Pinch: zoomen",
                "Click: listen from here · ⌘/Ctrl + wheel or pinch: zoom",
            ),
        ));
    }
    if let Some(v) = scrollbar(ui, l, (t0, t1), p.duration) {
        act.view = Some(v);
    }
    act
}

/// Horizontale Scrollleiste unter der Wellenform; gibt einen neuen Ausschnitt zurück.
fn scrollbar(ui: &mut egui::Ui, l: Lang, (t0, t1): (f64, f64), dur: f64) -> Option<(f64, f64)> {
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 12.0), egui::Sense::click_and_drag());
    let resp = resp.on_hover_text(l.t("Ziehen: Ausschnitt verschieben", "Drag: move the view"));
    let painter = ui.painter_at(rect);
    let track = rect.shrink2(vec2(10.0, 2.0));
    painter.rect_filled(track, 4.0, theme::GHOST.gamma_multiply(0.6));
    let x = |t: f64| track.left() + (t / dur.max(1e-9)) as f32 * track.width();
    let thumb = Rect::from_min_max(
        Pos2::new(x(t0), track.top()),
        Pos2::new(x(t1).max(x(t0) + 8.0), track.bottom()),
    );
    let active = resp.hovered() || resp.dragged();
    painter.rect_filled(
        thumb,
        4.0,
        theme::ACCENT.gamma_multiply(if active { 0.8 } else { 0.5 }),
    );
    // Ziehen oder Klick: Mitte des Ausschnitts unter den Zeiger
    let pos = resp
        .interact_pointer_pos()
        .filter(|_| resp.dragged() || resp.clicked())?;
    let t = ((pos.x - track.left()) / track.width()) as f64 * dur;
    let half = (t1 - t0) / 2.0;
    let v = clamp_view((t - half, t + half), dur);
    (v != (t0, t1)).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_point_under_mouse_and_limits() {
        let v = zoom_view((0.0, 100.0), 25.0, 2.0, 100.0);
        assert!(
            (v.0 - 12.5).abs() < 1e-9 && (v.1 - 62.5).abs() < 1e-9,
            "{v:?}"
        );
        // bis zur Mindestbreite, Mitte bleibt
        let v = zoom_view((10.0, 12.0), 10.5, 100.0, 100.0);
        assert!((v.1 - v.0 - MIN_SPAN).abs() < 1e-9 && (v.0 - 10.0).abs() < 1e-9);
        // herauszoomen endet bei der ganzen Länge
        assert_eq!(zoom_view((40.0, 60.0), 50.0, 0.01, 100.0), (0.0, 100.0));
    }

    #[test]
    fn clamp_keeps_view_inside() {
        assert_eq!(clamp_view((-5.0, 5.0), 100.0), (0.0, 10.0));
        assert_eq!(clamp_view((95.0, 105.0), 100.0), (90.0, 100.0));
        // kürzer als die Mindestbreite: ganze Datei
        assert_eq!(clamp_view((0.0, 0.1), 0.3), (0.0, 0.3));
    }

    #[test]
    fn clock_and_db_format() {
        assert_eq!(clock(65.4), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(db(0.5), "−6.0");
        assert_eq!(db(0.0), "−∞");
    }
}
