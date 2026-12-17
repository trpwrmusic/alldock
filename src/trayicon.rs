//! Taskleisten-Symbol, zur Laufzeit gezeichnet: zwei Schieberegler, passend zu heller und
//! dunkler Taskleiste; ein Punkt warnt, wenn der Akku eines Bluetooth-Geräts niedrig ist.

use tiny_skia::{BlendMode, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IconState {
    pub low_battery: bool,
    pub light_taskbar: bool,
}

pub fn render(size: u32, st: IconState) -> Vec<u8> {
    let mut pm = Pixmap::new(size, size).expect("Symbolgröße");
    let s = size as f32 / 24.0;
    let t = Transform::identity();
    let (r, g, b) = if st.light_taskbar { (26, 26, 28) } else { (255, 255, 255) };
    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color_rgba8(r, g, b, 255);
    let clear = Paint { blend_mode: BlendMode::Clear, anti_alias: true, ..Default::default() };
    let line = Stroke { width: (2.0 * s).max(1.4), line_cap: LineCap::Round, ..Default::default() };

    for (y, knob) in [(7.5, 15.5), (16.5, 8.5)] {
        let mut pb = PathBuilder::new();
        pb.move_to(3.0 * s, y * s);
        pb.line_to(21.0 * s, y * s);
        pm.stroke_path(&pb.finish().expect("Linie"), &paint, &line, t, None);
        // Griff als Ring: Fläche ausstanzen, dann den Rand ziehen.
        if let Some(c) = PathBuilder::from_circle(knob * s, y * s, 3.1 * s) {
            pm.fill_path(&c, &clear, FillRule::Winding, t, None);
            pm.stroke_path(&c, &paint, &line, t, None);
        }
    }

    if st.low_battery {
        if let Some(c) = PathBuilder::from_circle(19.0 * s, 19.0 * s, 4.8 * s) {
            pm.fill_path(&c, &clear, FillRule::Winding, t, None);
        }
        let mut warn = Paint::default();
        warn.anti_alias = true;
        warn.set_color_rgba8(255, 176, 32, 255);
        if let Some(c) = PathBuilder::from_circle(19.0 * s, 19.0 * s, 3.6 * s) {
            pm.fill_path(&c, &warn, FillRule::Winding, t, None);
        }
    }

    // tiny-skia speichert vormultipliziert, Windows erwartet gerades RGBA.
    let mut out = pm.take();
    for px in out.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    out
}
