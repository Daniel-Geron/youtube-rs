//! Soft color: the page's backdrop tint and the glow around the player ("ambient mode").
//! Both are meshes with per-vertex colors, so the CPU rasterizer blends them smoothly.

use crate::images::Glow;
use egui::{Color32, Mesh, Painter, Pos2, Rect, epaint::Vertex, pos2};

fn vertex(pos: Pos2, c: [f32; 3], a: f32) -> Vertex {
    let a = a.clamp(0.0, 1.0);
    Vertex { pos, uv: egui::epaint::WHITE_UV, color: Color32::from_rgba_unmultiplied(c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8) }
}

fn grid(painter: &Painter, area: Rect, nx: usize, ny: usize, hole: Rect, mut at: impl FnMut(Pos2) -> ([f32; 3], f32)) {
    let mut mesh = Mesh::default();
    for j in 0..=ny {
        for i in 0..=nx {
            let p = pos2(area.left() + area.width() * i as f32 / nx as f32, area.top() + area.height() * j as f32 / ny as f32);
            let (c, a) = at(p);
            mesh.vertices.push(vertex(p, c, a));
        }
    }
    let row = (nx + 1) as u32;
    for j in 0..ny as u32 {
        for i in 0..nx as u32 {
            let k = j * row + i;
            // cells the opaque player covers would be painted over anyway
            let (p0, p1) = (mesh.vertices[k as usize].pos, mesh.vertices[(k + row + 1) as usize].pos);
            if hole.contains(p0) && hole.contains(p1) {
                continue;
            }
            mesh.indices.extend_from_slice(&[k, k + 1, k + row, k + 1, k + row + 1, k + row]);
        }
    }
    painter.add(mesh);
}

/// A tint washing down from the top-left of the window: the playing video's color, or the
/// brand red when nothing plays. Faint, so text stays easy to read.
pub fn backdrop(painter: &Painter, r: Rect, tint: Color32, dark: bool) {
    let c = [tint.r() as f32, tint.g() as f32, tint.b() as f32];
    let strength = if dark { 0.30 } else { 0.14 };
    grid(painter, r, 4, 4, Rect::NOTHING, |p| {
        let fx = (p.x - r.left()) / r.width().max(1.0);
        let fy = (p.y - r.top()) / r.height().max(1.0);
        // strongest in the top-left corner, gone by the bottom of `r` (the caller passes the
        // window's upper part only, so the rest isn't blended for nothing)
        let a = strength * (1.0 - fx * 0.6).max(0.0) * (1.0 - fy).max(0.0).powf(1.6);
        (c, a)
    });
}

/// The video's colors spilling out around the player, fading with distance, as YouTube's
/// ambient mode does. Drawn before the player (which covers the middle).
pub fn ambient(painter: &Painter, video: Rect, bounds: Rect, glow: &Glow, strength: f32) {
    let reach = (video.width() * 0.14).clamp(60.0, 140.0);
    let area = video.expand(reach).intersect(bounds);
    if area.width() <= 0.0 || area.height() <= 0.0 {
        return;
    }
    grid(painter, area, 28, 18, video, |p| {
        let u = (p.x - video.left()) / video.width();
        let v = (p.y - video.top()) / video.height();
        let c = glow.sample(u, v);
        let dx = (video.left() - p.x).max(p.x - video.right()).max(0.0);
        let dy = (video.top() - p.y).max(p.y - video.bottom()).max(0.0);
        let d = (dx * dx + dy * dy).sqrt() / reach;
        let a = strength * (1.0 - d.min(1.0)).powi(2);
        (c, a)
    });
}
