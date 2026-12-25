//! A tiny CPU rasterizer for egui meshes.
//!
//! egui already anti-aliases by "feathering" (thin translucent triangles along edges), so a
//! plain point-sampled triangle filler with premultiplied-alpha blending gives the same result
//! as the GPU renderer. Rendering on the CPU means no OpenGL/DirectX driver is ever loaded,
//! which is where most of the memory of a typical GPU-backed UI goes.

use egui::epaint::{ClippedPrimitive, ImageDelta, Primitive, Vertex};
use egui::{ImageData, TextureId};
use std::collections::HashMap;

pub struct Texture {
    w: usize,
    h: usize,
    /// premultiplied sRGBA
    px: Vec<[u8; 4]>,
}

#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

impl Textures {
    pub fn set(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(img) = &delta.image;
        let [w, h] = img.resolution();
        let src = img.pixels().iter().map(|c| c.to_array());
        match delta.pos {
            None => {
                self.map.insert(id, Texture { w, h, px: src.collect() });
            }
            Some([x0, y0]) => {
                let Some(t) = self.map.get_mut(&id) else { return };
                let src: Vec<[u8; 4]> = src.collect();
                for y in 0..h {
                    let dy = y0 + y;
                    if dy >= t.h {
                        break;
                    }
                    let n = w.min(t.w.saturating_sub(x0));
                    let d = dy * t.w + x0;
                    t.px[d..d + n].copy_from_slice(&src[y * w..y * w + n]);
                }
            }
        }
    }

    pub fn free(&mut self, id: TextureId) {
        self.map.remove(&id);
    }
}

pub struct Target<'a> {
    pub buf: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

/// A horizontal band of the target: rows `y0..y1`, drawn by one thread.
struct Band<'a> {
    buf: &'a mut [u32],
    w: usize,
    y0: usize,
    y1: usize,
}

#[inline(always)]
fn mul(a: u8, b: u8) -> u8 {
    ((a as u32 * b as u32 + 127) / 255) as u8
}

#[inline(always)]
fn blend(dst: u32, s: [u8; 4]) -> u32 {
    let a = s[3] as u32;
    if a == 255 {
        return (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
    }
    if a == 0 && s[0] == 0 && s[1] == 0 && s[2] == 0 {
        return dst;
    }
    let inv = 255 - a;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let r = (s[0] as u32 + (dr * inv + 127) / 255).min(255);
    let g = (s[1] as u32 + (dg * inv + 127) / 255).min(255);
    let b = (s[2] as u32 + (db * inv + 127) / 255).min(255);
    r << 16 | g << 8 | b
}

impl Texture {
    #[inline(always)]
    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        // (the bit extra: halfway between two texels, always the same one)
        let x = ((u * self.w as f32 + 0.02) as isize).clamp(0, self.w as isize - 1) as usize;
        let y = ((v * self.h as f32 + 0.02) as isize).clamp(0, self.h as isize - 1) as usize;
        self.px[y * self.w + x]
    }
}

#[inline(always)]
fn modulate(t: [u8; 4], c: [u8; 4]) -> [u8; 4] {
    [mul(t[0], c[0]), mul(t[1], c[1]), mul(t[2], c[2]), mul(t[3], c[3])]
}

#[allow(dead_code)]
pub fn clear(target: &mut Target, rgb: u32) {
    target.buf.fill(rgb);
}

/// A mesh ready to draw: vertices in pixels, its texture and clip (in pixels).
struct Prep<'a> {
    verts: Vec<V>,
    indices: &'a [u32],
    tex: &'a Texture,
    clip: [usize; 4],
}

/// Paints the part of the frame at `origin` (pixels) into `target` (which is that part's size).
pub fn paint_region(target: &mut Target, textures: &Textures, prims: &[ClippedPrimitive], ppp: f32, origin: [f32; 2]) {
    paint_bands(target, textures, prims, ppp, origin, true);
}

fn paint_bands(target: &mut Target, textures: &Textures, prims: &[ClippedPrimitive], ppp: f32, origin: [f32; 2], parallel: bool) {
    let preps: Vec<Prep> = prims
        .iter()
        .filter_map(|p| {
            let Primitive::Mesh(mesh) = &p.primitive else { return None };
            let tex = textures.map.get(&mesh.texture_id)?;
            let clip = [
                ((p.clip_rect.min.x * ppp - origin[0]).round().max(0.0) as usize).min(target.w),
                ((p.clip_rect.min.y * ppp - origin[1]).round().max(0.0) as usize).min(target.h),
                ((p.clip_rect.max.x * ppp - origin[0]).round().max(0.0) as usize).min(target.w),
                ((p.clip_rect.max.y * ppp - origin[1]).round().max(0.0) as usize).min(target.h),
            ];
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                return None;
            }
            // shrink the clip to the mesh's own bounds, so bands it can't touch skip it whole
            let verts: Vec<V> = mesh
                .vertices
                .iter()
                .map(|v| {
                    let mut c = conv(v, ppp);
                    c.x -= origin[0];
                    c.y -= origin[1];
                    c
                })
                .collect();
            let (mut y_lo, mut y_hi) = (f32::MAX, f32::MIN);
            for v in &verts {
                y_lo = y_lo.min(v.y);
                y_hi = y_hi.max(v.y);
            }
            let clip = [clip[0], clip[1].max(y_lo.floor().max(0.0) as usize), clip[2], clip[3].min(y_hi.ceil().max(0.0) as usize)];
            (clip[1] < clip[3]).then_some(Prep { verts, indices: &mesh.indices, tex, clip })
        })
        .collect();

    let (w, h) = (target.w, target.h);
    if w == 0 || h == 0 {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    // bands smaller than the thread count would be all overhead; several per thread balances
    // the load (the top of a page is usually busier than the rest)
    let rows = if !parallel || h < 256 || threads == 1 { h } else { (h / (threads * 3)).max(16) };
    let draw = |band: &mut Band| {
        for p in &preps {
            let clip = [p.clip[0], p.clip[1].max(band.y0), p.clip[2], p.clip[3].min(band.y1)];
            if clip[1] < clip[3] {
                draw_mesh(band, p.tex, &p.verts, p.indices, clip);
            }
        }
    };
    let mut bands = target.buf[..w * h].chunks_mut(w * rows).enumerate().map(|(i, buf)| {
        let y0 = i * rows;
        let y1 = y0 + buf.len() / w;
        Band { buf, w, y0, y1 }
    });
    if rows >= h {
        if let Some(mut b) = bands.next() {
            draw(&mut b);
        }
        return;
    }
    let queue = std::sync::Mutex::new(bands);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.next());
                    let Some(mut b) = next else { break };
                    draw(&mut b);
                }
            });
        }
    });
}

#[derive(Clone, Copy)]
struct V {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    c: [f32; 4],
}

fn conv(v: &Vertex, ppp: f32) -> V {
    let c = v.color.to_array();
    V {
        x: v.pos.x * ppp,
        y: v.pos.y * ppp,
        u: v.uv.x,
        v: v.uv.y,
        c: [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32],
    }
}

/// Tie-breaking rule for pixels exactly on an edge: anti-symmetric, so a pixel on the edge
/// shared by two triangles is drawn by exactly one of them (no double-blended seams).
#[inline(always)]
fn owns_edge(a: &V, b: &V) -> bool {
    a.y > b.y || (a.y == b.y && a.x < b.x)
}

struct Grad {
    texel: [u8; 4],
    white: bool,
    step: [f32; 4],
}

/// Text: an upright rectangle showing its part of the texture at exactly one texel per pixel.
/// Copied straight across, texel by texel. Filling it as two triangles instead could pick the
/// texel next door where a letter lands between two pixels, which lost or doubled thin strokes.
/// Returns false if `q` is something else.
fn draw_glyph(t: &mut Band, tex: &Texture, verts: &[V], q: &[u32], clip: [usize; 4]) -> bool {
    let i = q[0];
    if q != [i, i + 1, i + 2, i + 2, i + 1, i + 3] {
        return false;
    }
    let Some([a, b, c, d]) = verts.get(i as usize..i as usize + 4) else { return false };
    if a.c != b.c || a.c != c.c || a.c != d.c {
        return false;
    }
    if a.y != b.y || c.y != d.y || a.x != c.x || b.x != d.x || a.v != b.v || c.v != d.v || a.u != c.u || b.u != d.u {
        return false;
    }
    let (tw, th) = ((d.u - a.u) * tex.w as f32, (d.v - a.v) * tex.h as f32);
    if tw < 0.5 || th < 0.5 || (d.x - a.x - tw).abs() > 0.05 || (d.y - a.y - th).abs() > 0.05 {
        return false;
    }
    // halves always go the same way, whatever the rounding error
    let snap = |v: f32| (v + 0.502).floor() as i64;
    let (x0, y0) = (snap(a.x), snap(a.y));
    let (u0, v0) = (snap(a.u * tex.w as f32), snap(a.v * tex.h as f32));
    let (w, h) = (tw.round() as i64, th.round() as i64);
    let color = a.c.map(|c| c as u8);
    let (cx0, cx1) = (x0.max(clip[0] as i64).max(x0 - u0), (x0 + w).min(clip[2] as i64).min(x0 - u0 + tex.w as i64));
    for y in y0.max(clip[1] as i64)..(y0 + h).min(clip[3] as i64) {
        let v = v0 + y - y0;
        if v < 0 || v >= tex.h as i64 || cx0 >= cx1 {
            continue;
        }
        let row = (y as usize - t.y0) * t.w;
        let from = v as usize * tex.w + (u0 + cx0 - x0) as usize;
        let to = &mut t.buf[row + cx0 as usize..row + cx1 as usize];
        for (d, s) in to.iter_mut().zip(&tex.px[from..]) {
            if *s != [0; 4] {
                *d = blend(*d, modulate(*s, color));
            }
        }
    }
    true
}

fn draw_mesh(t: &mut Band, tex: &Texture, verts: &[V], indices: &[u32], clip: [usize; 4]) {
    let mut skip = false;
    for (k, tri) in indices.chunks_exact(3).enumerate() {
        if std::mem::take(&mut skip) {
            continue;
        }
        let (Some(&a), Some(&b), Some(&c)) = (verts.get(tri[0] as usize), verts.get(tri[1] as usize), verts.get(tri[2] as usize)) else {
            continue;
        };
        // quick reject before any math: most triangles of a mesh lie outside a band
        if a.y.max(b.y).max(c.y) < clip[1] as f32 || a.y.min(b.y).min(c.y) >= clip[3] as f32 {
            continue;
        }
        if indices.get(k * 3..k * 3 + 6).is_some_and(|q| draw_glyph(t, tex, verts, q, clip)) {
            skip = true;
            continue;
        }
        let solid = a.c == b.c && b.c == c.c && a.u == b.u && b.u == c.u && a.v == b.v && b.v == c.v;
        let (a, mut b, mut c) = (a, b, c);
        let mut area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
        if area.abs() < 1e-8 {
            continue;
        }
        if area < 0.0 {
            std::mem::swap(&mut b, &mut c);
            area = -area;
        }
        let minx = a.x.min(b.x).min(c.x).floor().max(clip[0] as f32) as usize;
        let maxx = (a.x.max(b.x).max(c.x).ceil() as usize).min(clip[2]);
        let miny = a.y.min(b.y).min(c.y).floor().max(clip[1] as f32) as usize;
        let maxy = (a.y.max(b.y).max(c.y).ceil() as usize).min(clip[3]);
        if minx >= maxx || miny >= maxy {
            continue;
        }

        // Edge functions e(p) = A*x + B*y + C, positive inside.
        // e0 is opposite a (edge b->c), e1 opposite b (c->a), e2 opposite c (a->b).
        // (f64: the products are exact in that. In f32 they were off by up to 0.03 pixels far
        // from the top left corner, and pixels fell through between two triangles.)
        let edge = |p: &V, q: &V| {
            let (px, py, qx, qy) = (p.x as f64, p.y as f64, q.x as f64, q.y as f64);
            (py - qy, qx - px, px * qy - py * qx)
        };
        let e = [edge(&b, &c), edge(&c, &a), edge(&a, &b)];
        let own = [owns_edge(&b, &c), owns_edge(&c, &a), owns_edge(&a, &b)];
        let inv_area = 1.0 / area as f64;

        let solid_px = if solid {
            let s = tex.sample(a.u, a.v);
            let col = [a.c[0] as u8, a.c[1] as u8, a.c[2] as u8, a.c[3] as u8];
            Some(modulate(s, col))
        } else {
            None
        };
        if let Some(px) = solid_px {
            if px[3] == 0 && px[0] == 0 && px[1] == 0 && px[2] == 0 {
                continue;
            }
        }

        let grad = (solid_px.is_none() && a.u == b.u && b.u == c.u && a.v == b.v && b.v == c.v).then(|| {
            let texel = tex.sample(a.u, a.v);
            let mut step = [0f32; 4];
            for k in 0..4 {
                // d(color)/dx: each barycentric weight changes by e_i.0 / area per pixel
                step[k] = ((a.c[k] as f64 * e[0].0 + b.c[k] as f64 * e[1].0 + c.c[k] as f64 * e[2].0) * inv_area) as f32;
            }
            Grad { texel, white: texel == [255; 4], step }
        });

        for y in miny..maxy {
            let py = y as f64 + 0.5;
            // Find the span [lo, hi) of x where all edge functions are >= 0.
            let mut lo = minx as f64;
            let mut hi = maxx as f64;
            let mut empty = false;
            for (ea, eb, ec) in e {
                let k = eb * py + ec; // e = ea*x + k
                if ea > 0.0 {
                    lo = lo.max(-k / ea - 0.5 - 1.0);
                } else if ea < 0.0 {
                    hi = hi.min(-k / ea - 0.5 + 2.0);
                } else if k < 0.0 {
                    empty = true;
                }
            }
            if empty || lo >= hi {
                continue;
            }
            let x0 = (lo.floor().max(minx as f64)) as usize;
            let x1 = (hi.ceil() as usize).min(maxx);
            let row = (y - t.y0) * t.w;
            let weights = |x: usize| {
                let px = x as f64 + 0.5;
                (
                    e[0].0 * px + e[0].1 * py + e[0].2,
                    e[1].0 * px + e[1].1 * py + e[1].2,
                    e[2].0 * px + e[2].1 * py + e[2].2,
                )
            };
            let inside = |x: usize| {
                let (w0, w1, w2) = weights(x);
                !(w0 < 0.0 || w1 < 0.0 || w2 < 0.0)
                    && !((w0 == 0.0 && !own[0]) || (w1 == 0.0 && !own[1]) || (w2 == 0.0 && !own[2]))
            };
            // Triangles are convex: find the exact span ends, then fill without per-pixel tests.
            let Some(first) = (x0..x1).find(|&x| inside(x)) else { continue };
            let last = (first..x1).rev().find(|&x| inside(x)).unwrap_or(first);
            if let Some(s) = solid_px {
                let span = &mut t.buf[row + first..=row + last];
                if s[3] == 255 {
                    span.fill((s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32);
                } else {
                    for d in span {
                        *d = blend(*d, s);
                    }
                }
                continue;
            }
            if let Some(d) = &grad {
                // a color gradient with one texel (the backdrop, the ambient glow, shadows):
                // step the color along the span instead of re-solving it per pixel
                let (w0, w1, w2) = weights(first);
                let (l0, l1, l2) = ((w0 * inv_area) as f32, (w1 * inv_area) as f32, (w2 * inv_area) as f32);
                let span = &mut t.buf[row + first..=row + last];
                if d.white {
                    // 8.16 fixed point, no branches: this loop covers most of the window
                    let mut col = [0i32; 4];
                    let mut step = [0i32; 4];
                    for k in 0..4 {
                        col[k] = (((a.c[k] * l0 + b.c[k] * l1 + c.c[k] * l2).clamp(0.0, 255.0) + 0.5) * 65536.0) as i32;
                        step[k] = (d.step[k] * 65536.0) as i32;
                    }
                    for px in span {
                        let ch = |k: usize| (col[k] >> 16).clamp(0, 255) as u32;
                        let (r, g, b, al) = (ch(0), ch(1), ch(2), ch(3));
                        let inv = 255 - al;
                        let dst = *px;
                        let mix = |s: u32, dc: u32| (s + (dc * inv * 257 + 32896) / 65536).min(255);
                        *px = mix(r, (dst >> 16) & 0xff) << 16 | mix(g, (dst >> 8) & 0xff) << 8 | mix(b, dst & 0xff);
                        for k in 0..4 {
                            col[k] += step[k];
                        }
                    }
                } else {
                    let mut col = [0f32; 4];
                    for k in 0..4 {
                        col[k] = a.c[k] * l0 + b.c[k] * l1 + c.c[k] * l2 + 0.5;
                    }
                    for px in span {
                        let s = [col[0] as u8, col[1] as u8, col[2] as u8, col[3] as u8];
                        *px = blend(*px, modulate(d.texel, s));
                        for k in 0..4 {
                            col[k] += d.step[k];
                        }
                    }
                }
                continue;
            }
            for x in first..=last {
                let (w0, w1, w2) = weights(x);
                let src = match solid_px {
                    Some(s) => s,
                    None => {
                        let (l0, l1, l2) = ((w0 * inv_area) as f32, (w1 * inv_area) as f32, (w2 * inv_area) as f32);
                        let u = a.u * l0 + b.u * l1 + c.u * l2;
                        let v = a.v * l0 + b.v * l1 + c.v * l2;
                        let col = [
                            (a.c[0] * l0 + b.c[0] * l1 + c.c[0] * l2 + 0.5) as u8,
                            (a.c[1] * l0 + b.c[1] * l1 + c.c[1] * l2 + 0.5) as u8,
                            (a.c[2] * l0 + b.c[2] * l1 + c.c[2] * l2 + 0.5) as u8,
                            (a.c[3] * l0 + b.c[3] * l1 + c.c[3] * l2 + 0.5) as u8,
                        ];
                        modulate(tex.sample(u, v), col)
                    }
                };
                let d = &mut t.buf[row + x];
                *d = blend(*d, src);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ClippedShape, Shape, TessellationOptions, Tessellator};
    use egui::{Color32, Pos2, Rect, pos2};

    fn render(center: Pos2) -> Vec<u32> {
        let mut tex = Textures::default();
        // 1x1 white texture standing in for the font atlas
        let img = egui::ColorImage::new([1, 1], vec![Color32::WHITE]);
        tex.set(TextureId::Managed(0), &ImageDelta::full(img, Default::default()));
        let shape = Shape::circle_filled(center, 4.0, Color32::from_rgb(0, 150, 230));
        let clip = Rect::from_min_size(Pos2::ZERO, egui::vec2(20.0, 20.0));
        let mut t = Tessellator::new(1.0, TessellationOptions::default(), [1, 1], vec![]);
        let prims = t.tessellate_shapes(vec![ClippedShape { clip_rect: clip, shape, transform_after_tessellation: Default::default() }]);
        let mut buf = vec![0u32; 400];
        let mut target = Target { buf: &mut buf, w: 20, h: 20 };
        paint_region(&mut target, &tex, &prims, 1.0, [0.0, 0.0]);
        buf
    }

    #[test]
    fn bands_match_one_pass() {
        let mut tex = Textures::default();
        let img = egui::ColorImage::new([2, 2], vec![Color32::WHITE, Color32::RED, Color32::GREEN, Color32::BLUE]);
        tex.set(TextureId::Managed(0), &ImageDelta::full(img, Default::default()));
        let (w, h) = (300usize, 700usize);
        let clip = Rect::from_min_size(Pos2::ZERO, egui::vec2(w as f32, h as f32));
        let mut shapes = vec![];
        for i in 0..40 {
            let f = i as f32;
            let c = Color32::from_rgba_unmultiplied((i * 37 % 255) as u8, (i * 91 % 255) as u8, 200, (60 + i * 5) as u8);
            shapes.push(Shape::circle_filled(pos2(13.0 + f * 7.1, 9.0 + f * 17.3), 6.0 + f, c));
            shapes.push(Shape::rect_filled(Rect::from_min_size(pos2(f * 5.3, f * 16.7), egui::vec2(80.0, 33.3)), 6.0, c));
        }
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(pos2(0.0, 0.0), Color32::RED);
        mesh.colored_vertex(pos2(300.0, 0.0), Color32::from_rgba_unmultiplied(0, 0, 255, 40));
        mesh.colored_vertex(pos2(0.0, 700.0), Color32::TRANSPARENT);
        mesh.add_triangle(0, 1, 2);
        shapes.insert(0, Shape::mesh(mesh));
        let mut t = Tessellator::new(1.0, TessellationOptions::default(), [2, 2], vec![]);
        let prims = t.tessellate_shapes(shapes.into_iter().map(|shape| ClippedShape { clip_rect: clip, shape, transform_after_tessellation: Default::default() }).collect());
        let run = |parallel: bool| {
            let mut buf = vec![0x0f0f0fu32; w * h];
            paint_bands(&mut Target { buf: &mut buf, w, h }, &tex, &prims, 1.0, [0.0, 0.0], parallel);
            buf
        };
        assert!(run(true) == run(false), "banded render differs from a single pass");
    }

    /// Text at a zoom that puts it between pixels, far from the top left (a wide screen): each
    /// of its pixel columns and rows shows once, none skipped or doubled.
    #[test]
    fn textures_keep_every_column() {
        let (tw, th) = (64usize, 64usize);
        let px = (0..tw * th).map(|i| Color32::from_rgb((i % tw) as u8, (i / tw) as u8, 9)).collect();
        let mut tex = Textures::default();
        tex.set(TextureId::Managed(0), &ImageDelta::full(egui::ColorImage::new([tw, th], px), Default::default()));
        let (w, h) = (5120usize, 1400usize);
        let ppp = 1.05;
        let mut buf = vec![0u32; w * h];
        for k in 0..64 {
            let (x, y) = (5000.0 + k as f32 / 16.0, 1340.0 + k as f32 / 16.0);
            let (gw, gh) = (7.0, 12.0);
            let mut mesh = egui::Mesh::default();
            let uv = Rect::from_min_max(pos2(20.0 / tw as f32, 30.0 / th as f32), pos2((20.0 + gw) / tw as f32, (30.0 + gh) / th as f32));
            mesh.add_rect_with_uv(Rect::from_min_size(pos2(x / ppp, y / ppp), egui::vec2(gw / ppp, gh / ppp)), uv, Color32::WHITE);
            let clip_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(w as f32, h as f32));
            buf.fill(0);
            paint_region(&mut Target { buf: &mut buf, w, h }, &tex, &[ClippedPrimitive { clip_rect, primitive: Primitive::Mesh(mesh) }], ppp, [0.0, 0.0]);
            let at = |x: usize, y: usize| buf[y * w + x];
            // (inside the edges, which may go either way)
            for yy in y as usize + 1..y as usize + 10 {
                for xx in x as usize + 1..x as usize + 5 {
                    let (c, right, below) = (at(xx, yy), at(xx + 1, yy), at(xx, yy + 1));
                    assert_eq!((right >> 16) as i32 - (c >> 16) as i32, 1, "columns at {xx},{yy} of {x},{y}");
                    assert_eq!((below >> 8 & 0xff) as i32 - (c >> 8 & 0xff) as i32, 1, "rows at {xx},{yy} of {x},{y}");
                }
            }
        }
    }

    #[test]
    fn small_circles_are_round() {
        for k in 0..10 {
            let c = pos2(10.0 + k as f32 * 0.1, 10.0 + k as f32 * 0.13);
            let buf = render(c);
            let corner = buf[(c.y as usize - 4) * 20 + (c.x as usize - 4)];
            let s: String = (0..20).map(|y| (0..20).map(|x| if buf[y*20+x] & 0xff > 200 { '#' } else if buf[y*20+x] != 0 { '+' } else { '.' }).collect::<String>() + "\n").collect();
            assert!(corner & 0xff < 120, "corner filled at {c:?}\n{s}");
        }
    }

    /// Every whole pixel of a rounded box is filled, wherever it is: its corners are made of thin
    /// triangles, and rounding errors left holes between those.
    #[test]
    fn round_corners_have_no_holes() {
        let mut tex = Textures::default();
        tex.set(TextureId::Managed(0), &ImageDelta::full(egui::ColorImage::new([1, 1], vec![Color32::WHITE]), Default::default()));
        let (w, h) = (1600, 1000);
        let mut holes = vec![];
        for k in 0..60 {
            let r = Rect::from_min_size(pos2(24.0 + (k * 19) as f32, 13.0 + (k * 14) as f32), egui::vec2(60.0 + (k * 5) as f32, 48.0));
            let radius = [4.0, 8.0, 12.0, 16.0, 20.0, 24.0][k % 6];
            let mut t = Tessellator::new(1.0, TessellationOptions::default(), [1, 1], vec![]);
            let prims = t.tessellate_shapes(vec![ClippedShape { clip_rect: Rect::EVERYTHING, shape: Shape::rect_filled(r, radius, Color32::WHITE), transform_after_tessellation: Default::default() }]);
            let mut buf = vec![0u32; w * h];
            paint_region(&mut Target { buf: &mut buf, w, h }, &tex, &prims, 1.0, [0.0, 0.0]);
            for y in r.top() as usize..r.bottom() as usize {
                for x in r.left() as usize..(r.right() as usize).min(w) {
                    // how far the pixel's middle is inside of the box
                    let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
                    let c = pos2(p.x.clamp(r.left() + radius, r.right() - radius), p.y.clamp(r.top() + radius, r.bottom() - radius));
                    let straight = p.x == c.x || p.y == c.y;
                    if radius - p.distance(c) > if straight { 0.49 } else { 0.8 } && buf[y * w + x] != 0xffffff {
                        holes.push((k, x, y));
                    }
                }
            }
        }
        assert!(holes.is_empty(), "{} holes, the first at {:?}", holes.len(), holes[0]);
    }
}
