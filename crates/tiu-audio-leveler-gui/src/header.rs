//! Hilfen für die Kopfzeile (FRAMEWORK.md §6): künstlich fetter Titel und
//! Programm-Icon in exakt passender Pixelgröße.
//! Herkunft: Compressed JPG, `crates/compressed-jpg-gui/src/header.rs` (MIT OR Apache-2.0),
//! über die Framework-Vorlage `vorlagen/gui/src/header.rs`; im echten Fenster
//! (1080p ohne Retina und Retina) geprüft.

use eframe::egui;

/// Fetter Text. Die eingebaute egui-Schrift gibt es nur als „Ubuntu Light“;
/// statt eine weitere Schrift einzubetten, wird der Text mit kleinem
/// waagerechtem Versatz mehrfach gezeichnet (künstliches Fett).
pub(crate) fn bold_text(ui: &mut egui::Ui, text: &str, size: f32, color: egui::Color32) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(size), color);
    let extra = size * 0.06;
    let (rect, resp) =
        ui.allocate_exact_size(galley.size() + egui::vec2(extra, 0.0), egui::Sense::hover());
    let steps = 4;
    for k in 0..=steps {
        let dx = extra * k as f32 / steps as f32;
        ui.painter()
            .galley(rect.min + egui::vec2(dx, 0.0), galley.clone(), color);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
}

/// Programm-Icon in exakt `px` × `px` Pixeln: flächengewichtete Verkleinerung
/// des 1024-px-Originals (jedes Quellpixel zählt mit seinem Flächenanteil),
/// mit vormultipliziertem Alpha, damit an den Rändern keine dunklen Säume entstehen.
pub fn icon_image(px: usize) -> egui::ColorImage {
    let Ok(d) = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))
    else {
        return egui::ColorImage::new([1, 1], vec![egui::Color32::TRANSPARENT]);
    };
    let (sw, sh) = (d.width as usize, d.height as usize);
    // vormultipliziert, als Gleitkomma
    let src: Vec<[f32; 4]> = d
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = p[3] as f32 / 255.0;
            [
                p[0] as f32 * a,
                p[1] as f32 * a,
                p[2] as f32 * a,
                p[3] as f32,
            ]
        })
        .collect();
    // Gewichte je Zielpixel einer Achse: (Quellindex, Anteil)
    let weights = |n_src: usize, n_dst: usize| -> Vec<Vec<(usize, f32)>> {
        let scale = n_src as f32 / n_dst as f32;
        (0..n_dst)
            .map(|i| {
                let (a, b) = (i as f32 * scale, (i + 1) as f32 * scale);
                let mut v = Vec::new();
                let mut k = a.floor() as usize;
                while (k as f32) < b && k < n_src {
                    let w = (b.min(k as f32 + 1.0) - a.max(k as f32)) / scale;
                    if w > 0.0 {
                        v.push((k, w));
                    }
                    k += 1;
                }
                v
            })
            .collect()
    };
    let (wx, wy) = (weights(sw, px), weights(sh, px));
    // erst waagerecht, dann senkrecht
    let mut tmp = vec![[0f32; 4]; px * sh];
    for y in 0..sh {
        for (x, ws) in wx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for &(k, w) in ws {
                let s = src[y * sw + k];
                for c in 0..4 {
                    acc[c] += s[c] * w;
                }
            }
            tmp[y * px + x] = acc;
        }
    }
    let mut out = Vec::with_capacity(px * px);
    for ws in &wy {
        for x in 0..px {
            let mut acc = [0f32; 4];
            for &(k, w) in ws {
                let s = tmp[k * px + x];
                for c in 0..4 {
                    acc[c] += s[c] * w;
                }
            }
            let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
            out.push(egui::Color32::from_rgba_premultiplied(
                q(acc[0]),
                q(acc[1]),
                q(acc[2]),
                q(acc[3]),
            ));
        }
    }
    egui::ColorImage::new([px, px], out)
}
