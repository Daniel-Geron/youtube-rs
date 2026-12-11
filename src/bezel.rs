//! Little animations drawn by mpv itself over the video: the play / pause circle that swells
//! and fades (as on YouTube), the "10 seconds" seek hint at the side, and the volume pill.
//!
//! The video is mpv's own window, so our egui frames can't paint over it; mpv's OSD can.
//! Each animation is ~30 `osd-overlay` updates of ASS vector shapes from a short-lived
//! thread: no textures, no fonts loaded, nothing kept once it's done. A newer animation
//! cancels the one before it.

use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// The overlay id ours use (mpv's own OSD and other scripts use others).
const ID: u64 = 63;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bezel {
    Play,
    Pause,
    /// seconds seeked (negative: back), summed over quick repeats
    Seek(f64),
    /// volume in percent, muted
    Volume(f64, bool),
}

/// Plays `b` over the video window of `size` (pixels) through mpv's command channel.
pub fn show(cmd: &Sender<Value>, generation: &Arc<AtomicU64>, size: (i32, i32), b: Bezel) {
    let (w, h) = size;
    if w < 40 || h < 40 {
        return;
    }
    let my = generation.fetch_add(1, Ordering::SeqCst) + 1;
    let (cmd, generation) = (cmd.clone(), generation.clone());
    let total = match b {
        Bezel::Play | Bezel::Pause => 0.5,
        Bezel::Seek(_) => 0.75,
        Bezel::Volume(..) => 0.9,
    };
    let _ = std::thread::Builder::new().name("bezel".into()).stack_size(64 * 1024).spawn(move || {
        let start = Instant::now();
        loop {
            if generation.load(Ordering::SeqCst) != my {
                return; // a newer one took over the overlay
            }
            let t = start.elapsed().as_secs_f32() / total;
            if t >= 1.0 {
                break;
            }
            let data = frame(b, w as f32, h as f32, t);
            let _ = cmd.send(json!({ "name": "osd-overlay", "id": ID, "format": "ass-events", "data": data, "res_x": w, "res_y": h, "z": 10 }));
            std::thread::sleep(Duration::from_millis(16));
        }
        if generation.load(Ordering::SeqCst) == my {
            let _ = cmd.send(json!({ "name": "osd-overlay", "id": ID, "format": "none", "data": "" }));
        }
    });
}

/// ASS alpha (00 opaque … FF clear) for an opacity 0..1.
fn alpha(o: f32) -> String {
    format!("{:02X}", (255.0 * (1.0 - o.clamp(0.0, 1.0))).round() as u8)
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// A filled circle of radius `r` as an ASS drawing (four Bézier quarters).
fn circle(r: f32) -> String {
    let k = r * 0.5523;
    let f = |v: f32| format!("{:.1}", v + r);
    format!(
        "m {} {} b {} {} {} {} {} {} b {} {} {} {} {} {} b {} {} {} {} {} {} b {} {} {} {} {} {}",
        f(0.0), f(-r),
        f(k), f(-r), f(r), f(-k), f(r), f(0.0),
        f(r), f(k), f(k), f(r), f(0.0), f(r),
        f(-k), f(r), f(-r), f(k), f(-r), f(0.0),
        f(-r), f(-k), f(-k), f(-r), f(0.0), f(-r),
    )
}

/// A rounded rectangle `w`×`h` with corner radius `r`.
fn rounded(w: f32, h: f32, r: f32) -> String {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.4477; // 1 - 0.5523
    format!(
        "m {r:.1} 0 l {a:.1} 0 b {b:.1} 0 {w:.1} {k:.1} {w:.1} {r:.1} l {w:.1} {c:.1} b {w:.1} {d:.1} {b:.1} {h:.1} {a:.1} {h:.1} l {r:.1} {h:.1} b {k:.1} {h:.1} 0 {d:.1} 0 {c:.1} l 0 {r:.1} b 0 {k:.1} {k:.1} 0 {r:.1} 0",
        a = w - r,
        b = w - k,
        c = h - r,
        d = h - k,
    )
}

/// One shape event: a drawing centered on (x, y), filled with `color` (BBGGRR) at `opacity`,
/// scaled by `scale`.
fn shape(x: f32, y: f32, drawing: &str, color: &str, opacity: f32, scale: f32) -> String {
    let s = (scale * 100.0).round();
    format!("{{\\an5\\pos({x:.1},{y:.1})\\bord0\\shad0\\blur0\\1c&H{color}&\\1a&H{}&\\fscx{s}\\fscy{s}\\p1}}{drawing}", alpha(opacity))
}

fn text(x: f32, y: f32, size: f32, s: &str, opacity: f32) -> String {
    format!("{{\\an8\\pos({x:.1},{y:.1})\\fs{size:.0}\\bord1.2\\shad0\\1c&HFFFFFF&\\3c&H000000&\\1a&H{a}&\\3a&H{a}&}}{s}", a = alpha(opacity))
}

fn frame(b: Bezel, w: f32, h: f32, t: f32) -> String {
    let unit = (w.min(h) / 720.0).clamp(0.35, 2.0);
    let (cx, cy) = (w / 2.0, h / 2.0);
    match b {
        Bezel::Play | Bezel::Pause => {
            // appears at once, swells and fades
            let e = ease_out(t);
            let scale = 1.0 + 0.55 * e;
            let o = 1.0 - e;
            let r = 38.0 * unit;
            let icon = if b == Bezel::Play {
                // a triangle, nudged right so it looks centered in the circle
                let s = r * 0.9;
                format!("m 0 0 l {:.1} {:.1} l 0 {:.1}", s * 0.87, s / 2.0, s)
            } else {
                let (bw, bh, gap) = (r * 0.26, r * 0.9, r * 0.24);
                format!("m 0 0 l {bw:.1} 0 l {bw:.1} {bh:.1} l 0 {bh:.1} m {x2:.1} 0 l {x3:.1} 0 l {x3:.1} {bh:.1} l {x2:.1} {bh:.1}", x2 = bw + gap, x3 = bw * 2.0 + gap)
            };
            let nudge = if b == Bezel::Play { r * 0.08 * scale } else { 0.0 };
            [shape(cx, cy, &circle(r), "000000", 0.55 * o, scale), shape(cx + nudge, cy, &icon, "FFFFFF", o, scale)].join("\n")
        }
        Bezel::Seek(secs) => {
            // fades in fast, holds, fades out; on the side it went to
            let o = if t < 0.15 { t / 0.15 } else if t > 0.6 { 1.0 - (t - 0.6) / 0.4 } else { 1.0 };
            let fwd = secs > 0.0;
            let x = if fwd { w * 0.78 } else { w * 0.22 };
            let r = 44.0 * unit;
            // two small arrowheads, the leading one brighter, sweeping the way it went
            let s = r * 0.42;
            let tri = if fwd { format!("m 0 0 l {:.1} {:.1} l 0 {:.1}", s * 0.87, s / 2.0, s) } else { format!("m {:.1} 0 l 0 {:.1} l {:.1} {:.1}", s * 0.87, s / 2.0, s * 0.87, s) };
            let dir = if fwd { 1.0 } else { -1.0 };
            let sweep = dir * s * 0.25 * ease_out((t / 0.4).min(1.0));
            let n = secs.abs().round() as i64;
            let label = if n == 1 { "1 second".to_string() } else { format!("{n} seconds") };
            [
                shape(x, cy, &circle(r), "000000", 0.5 * o, 1.0),
                shape(x - dir * s * 0.45 + sweep, cy - r * 0.12, &tri, "FFFFFF", 0.55 * o, 1.0),
                shape(x + dir * s * 0.45 + sweep, cy - r * 0.12, &tri, "FFFFFF", o, 1.0),
                text(x, cy + r * 0.28, 13.0 * unit * 1.4, &label, o),
            ]
            .join("\n")
        }
        Bezel::Volume(v, muted) => {
            // a pill near the top: a level bar and the percent
            let o = if t < 0.12 { t / 0.12 } else if t > 0.65 { 1.0 - (t - 0.65) / 0.35 } else { 1.0 };
            let (pw, ph) = (220.0 * unit, 44.0 * unit);
            let y = h * 0.16;
            let level = if muted { 0.0 } else { (v / 100.0).clamp(0.0, 1.0) as f32 };
            let (tw, th) = (pw * 0.52, 6.0 * unit);
            let tx = cx - pw / 2.0 + 18.0 * unit;
            let fill = (tw * level).max(0.5);
            let label = if muted { "Muted".to_string() } else { format!("{v:.0}%") };
            [
                shape(cx, y, &rounded(pw, ph, ph / 2.0), "000000", 0.6 * o, 1.0),
                shape(tx + tw / 2.0, y, &rounded(tw, th, th / 2.0), "FFFFFF", 0.3 * o, 1.0),
                shape(tx + fill / 2.0, y, &rounded(fill, th, th / 2.0), "FFFFFF", o, 1.0),
                text(cx + pw / 2.0 - 46.0 * unit, y - 11.0 * unit, 15.0 * unit * 1.3, &label, o),
            ]
            .join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_well_formed() {
        for b in [Bezel::Play, Bezel::Pause, Bezel::Seek(-10.0), Bezel::Seek(20.0), Bezel::Volume(55.0, false), Bezel::Volume(0.0, true)] {
            for t in [0.0, 0.3, 0.99] {
                let f = frame(b, 1280.0, 720.0, t);
                assert_eq!(f.matches('{').count(), f.matches('}').count(), "{b:?}: {f}");
                assert!(!f.contains("NaN") && !f.contains("inf"), "{b:?}: {f}");
            }
        }
        assert_eq!(alpha(1.0), "00");
        assert_eq!(alpha(0.0), "FF");
    }
}
