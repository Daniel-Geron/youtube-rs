//! The app icon, drawn in code (no image files or decoders needed).

/// RGBA pixels of a `size`×`size` icon: "TV buddy", a smiling old TV with antennas (the
/// video sibling of ytm-rs's smiling screen), coral at the top shading into red.
/// Hard-edged; `smooth` draws it larger and averages it down for smooth edges.
pub fn rgba(size: usize) -> (Vec<u8>, u32, u32) {
    let k = 64.0 / size as f32; // work in 64-unit design coordinates
    let mut px = vec![0u8; size * size * 4];
    let coral = [0xff as f32, 0x6a as f32, 0x4d as f32];
    let red = [0xe8 as f32, 0x17 as f32, 0x3a as f32];
    // distance from p to the segment a–b
    let seg = |p: (f32, f32), a: (f32, f32), b: (f32, f32)| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
    };
    // the smile: a quadratic curve from (20, 41) through control point (32, 52) to (44, 41)
    let smile: Vec<(f32, f32)> = (0..=24)
        .map(|i| {
            let t = i as f32 / 24.0;
            let u = 1.0 - t;
            (u * u * 20.0 + 2.0 * u * t * 32.0 + t * t * 44.0, u * u * 41.0 + 2.0 * u * t * 52.0 + t * t * 41.0)
        })
        .collect();
    let (x0, y0, x1, y1, r) = (3.0f32, 14.0f32, 61.0f32, 58.0f32, 14.0f32);
    for y in 0..size {
        for x in 0..size {
            let p = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            let dist = |c: (f32, f32)| ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt();
            let dx = (x0 + r - p.0).max(p.0 - (x1 - r)).max(0.0);
            let dy = (y0 + r - p.1).max(p.1 - (y1 - r)).max(0.0);
            let in_body = p.0 >= x0 && p.0 <= x1 && p.1 >= y0 && p.1 <= y1 && (dx * dx + dy * dy).sqrt() <= r;
            let c: Option<[f32; 3]> = if in_body {
                let face = dist((23.0, 31.0)) <= 4.6 || dist((41.0, 31.0)) <= 4.6 || smile.windows(2).any(|w| seg(p, w[0], w[1]) <= 2.5);
                if face {
                    Some([255.0; 3])
                } else {
                    let t = ((p.1 - y0) / (y1 - y0)).clamp(0.0, 1.0);
                    Some([0, 1, 2].map(|i| coral[i] + (red[i] - coral[i]) * t))
                }
            } else if dist((22.0, 4.5)) <= 3.2 || dist((42.0, 4.5)) <= 3.2 {
                Some(coral)
            } else if seg(p, (22.0, 4.0), (32.0, 15.0)) <= 2.0 || seg(p, (42.0, 4.0), (32.0, 15.0)) <= 2.0 {
                Some(red)
            } else {
                None
            };
            if let Some(c) = c {
                let i = (y * size + x) * 4;
                px[i..i + 3].copy_from_slice(&c.map(|v| v.round() as u8));
                px[i + 3] = 255;
            }
        }
    }
    (px, size as u32, size as u32)
}

/// The icon drawn 4× larger and averaged down, for smooth edges.
pub fn smooth(size: usize) -> Vec<u8> {
    let k = 4;
    let (big, _, _) = rgba(size * k);
    let mut out = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0u32; 4];
            for dy in 0..k {
                for dx in 0..k {
                    let i = ((y * k + dy) * size * k + x * k + dx) * 4;
                    let a = big[i + 3] as u32;
                    for c in 0..3 {
                        acc[c] += big[i + c] as u32 * a;
                    }
                    acc[3] += a;
                }
            }
            let o = (y * size + x) * 4;
            if acc[3] > 0 {
                for c in 0..3 {
                    out[o + c] = (acc[c] / acc[3]) as u8;
                }
                out[o + 3] = (acc[3] / (k * k) as u32) as u8;
            }
        }
    }
    out
}

// ------------------------------------------------------------------ tiny PNG encoder

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// Uncompressed ("stored" deflate) RGBA PNG.
pub fn png(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * 4 + 1) as usize * h as usize);
    for row in rgba.chunks_exact(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push((i + 1 == chunks.len()) as u8);
        let n = c.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc() {
        assert_eq!(super::crc32(b"IEND"), 0xae42_6082);
    }
}

#[cfg(test)]
mod look {
    /// ICON_PNG=path writes the icon at 256 px, to look at it.
    #[test]
    #[ignore]
    fn write_png() {
        let path = std::env::var("ICON_PNG").unwrap();
        std::fs::write(path, super::png(&super::smooth(256), 256, 256)).unwrap();
    }
}
