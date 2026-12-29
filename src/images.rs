//! Thumbnails and avatars: fetched by a small LIFO worker pool (what's on screen now loads
//! first), cached on disk, decoded and shrunk off the UI thread. Textures that haven't been
//! drawn for a while are freed, so memory stays flat however far you scroll.

use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
pub struct Pool {
    q: Arc<(Mutex<VecDeque<Job>>, Condvar)>,
}

impl Pool {
    pub fn new(threads: usize) -> Pool {
        let q: Arc<(Mutex<VecDeque<Job>>, Condvar)> = Arc::default();
        for _ in 0..threads {
            let q = q.clone();
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let mut g = q.0.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(j) = g.pop_back() {
                                break j;
                            }
                            g = q.1.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    job();
                }
            });
        }
        Pool { q }
    }

    pub fn push(&self, job: impl FnOnce() + Send + 'static) {
        let mut g = self.q.0.lock().unwrap_or_else(|e| e.into_inner());
        g.push_back(Box::new(job));
        // drop the oldest requests (things scrolled past long ago)
        while g.len() > 300 {
            g.pop_front();
        }
        self.q.1.notify_one();
    }
}

enum Entry {
    Loading,
    /// the texture, the frame it was last used, and when it arrived (ui time, for fading in)
    Ready(TextureHandle, u64, f64),
    /// no picture there; or, with a time, the connection failed: asked for again after it
    Failed(Option<Instant>),
}

/// How long after a failed connection a picture is asked for again.
const RETRY: Duration = Duration::from_secs(10);

/// What became of a picture that was asked for.
enum Got {
    Image(ColorImage),
    /// there's none, or it can't be read
    Nothing,
    /// the connection or the server failed
    Offline,
    /// the pool dropped the request for newer ones
    Dropped,
}

/// A picture being fetched. However that ends, `Images` hears of it: also when the pool drops
/// the request, which would otherwise count as loading forever.
struct Request {
    url: String,
    tx: Sender<(String, Got)>,
    got: Got,
}

impl Drop for Request {
    fn drop(&mut self) {
        let _ = self.tx.send((std::mem::take(&mut self.url), std::mem::replace(&mut self.got, Got::Dropped)));
    }
}

/// Whether a failed download is worth another try: no connection, or a server that's down or
/// busy; not "there's no such picture".
fn passing(e: &str) -> bool {
    !e.starts_with("HTTP ") || e.starts_with("HTTP 5") || e == "HTTP 429"
}

pub struct Images {
    ctx: egui::Context,
    pool: Pool,
    map: HashMap<String, Entry>,
    tx: Sender<(String, Got)>,
    rx: Receiver<(String, Got)>,
    frame: u64,
    glows: HashMap<String, Option<Arc<Glow>>>,
    gtx: Sender<(String, Option<Glow>)>,
    grx: Receiver<(String, Option<Glow>)>,
}

fn cache_path(url: &str) -> PathBuf {
    let h = url.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    let dir = crate::store::cache_dir().join("img");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{h:016x}"))
}

fn decode(bytes: &[u8], max_w: u32) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > max_w { img.thumbnail(max_w, max_w * 4) } else { img };
    let rgba = img.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

/// A thumbnail shrunk to a few dozen blurred pixels, sampled smoothly.
pub struct Glow {
    w: usize,
    h: usize,
    px: Vec<[f32; 3]>,
    /// the picture's overall color, made a little more vivid (for tinting the page)
    pub tint: egui::Color32,
}

impl Glow {
    const W: u32 = 24;
    const H: u32 = 14;

    fn from_bytes(bytes: &[u8]) -> Option<Glow> {
        let img = image::load_from_memory(bytes).ok()?;
        // YouTube's 4:3 "hq" thumbnails have black bars top and bottom: crop to 16:9
        let (w, h) = (img.width(), img.height());
        let img = if w * 3 == h * 4 { img.crop_imm(0, h / 8, w, h * 3 / 4) } else { img };
        Some(Self::from_image(&img))
    }

    /// Between `a` (t = 0) and `b` (t = 1), for fading from one to the other.
    pub fn mix(a: &Glow, b: &Glow, t: f32) -> Glow {
        let px = a.px.iter().zip(&b.px).map(|(x, y)| [x[0] + (y[0] - x[0]) * t, x[1] + (y[1] - x[1]) * t, x[2] + (y[2] - x[2]) * t]).collect();
        let (ta, tb) = (a.tint, b.tint);
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
        Glow { w: b.w, h: b.h, px, tint: egui::Color32::from_rgb(l(ta.r(), tb.r()), l(ta.g(), tb.g()), l(ta.b(), tb.b())) }
    }

    fn from_image(img: &image::DynamicImage) -> Glow {
        let small = img.resize_exact(Self::W, Self::H, image::imageops::FilterType::Triangle);
        let small = image::imageops::blur(&small.to_rgb8(), 1.0);
        let px: Vec<[f32; 3]> = small.pixels().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect();
        let n = px.len().max(1) as f32;
        let avg = px.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]).map(|c| c / n);
        // push away from grey so the tint reads as a color
        let grey = (avg[0] + avg[1] + avg[2]) / 3.0;
        let vivid = avg.map(|c| (grey + (c - grey) * 1.8).clamp(0.0, 255.0));
        let peak = vivid.iter().cloned().fold(1.0f32, f32::max);
        let lift = if peak < 150.0 { 150.0 / peak } else { 1.0 };
        let t = vivid.map(|c| (c * lift).min(255.0) as u8);
        Glow { w: Self::W as usize, h: Self::H as usize, px, tint: egui::Color32::from_rgb(t[0], t[1], t[2]) }
    }

    /// The color at (u, v) in 0..1 (clamped), bilinear.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 3] {
        let x = (u.clamp(0.0, 1.0) * (self.w - 1) as f32).min((self.w - 1) as f32);
        let y = (v.clamp(0.0, 1.0) * (self.h - 1) as f32).min((self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |x: usize, y: usize| self.px[y * self.w + x];
        let lerp = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
        lerp(lerp(p(x0, y0), p(x1, y0), fx), lerp(p(x0, y1), p(x1, y1), fx), fy)
    }
}

/// Deletes cached images not used for two weeks.
pub fn prune_cache() {
    std::thread::spawn(|| {
        let dir = crate::store::cache_dir().join("img");
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let limit = std::time::SystemTime::now() - std::time::Duration::from_secs(14 * 86400);
        for e in rd.flatten() {
            if e.metadata().and_then(|m| m.modified()).map(|t| t < limit).unwrap_or(false) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    });
}

impl Images {
    pub fn new(ctx: &egui::Context, pool: Pool) -> Images {
        let (tx, rx) = channel();
        let (gtx, grx) = channel();
        Images { ctx: ctx.clone(), pool, map: HashMap::new(), tx, rx, frame: 0, glows: HashMap::new(), gtx, grx }
    }

    /// The texture for `url`, or None while it loads (it is requested on first call).
    pub fn get(&mut self, url: &str, max_w: u32) -> Option<TextureHandle> {
        if url.is_empty() {
            return None;
        }
        let frame = self.frame;
        match self.map.get_mut(url) {
            Some(Entry::Ready(t, used, _)) => {
                *used = frame;
                return Some(t.clone());
            }
            Some(Entry::Failed(Some(again))) if *again <= Instant::now() => {}
            Some(_) => return None,
            None => {}
        }
        self.map.insert(url.to_string(), Entry::Loading);
        let mut req = Request { url: url.to_string(), tx: self.tx.clone(), got: Got::Dropped };
        let ctx = self.ctx.clone();
        self.pool.push(move || {
            let path = cache_path(&req.url);
            let bytes = std::fs::read(&path).or_else(|_| {
                crate::yt::get_bytes(&req.url).inspect(|b| {
                    let _ = std::fs::write(&path, b);
                })
            });
            req.got = match bytes {
                Ok(b) => decode(&b, max_w).map_or(Got::Nothing, Got::Image),
                Err(e) if passing(&e) => Got::Offline,
                Err(_) => Got::Nothing,
            };
            drop(req);
            ctx.request_repaint();
        });
        None
    }

    /// A tiny, blurred copy of a thumbnail (for the glow around the player and the page's
    /// tint), or None while it loads.
    pub fn glow(&mut self, url: &str) -> Option<Arc<Glow>> {
        if url.is_empty() {
            return None;
        }
        if let Some(g) = self.glows.get(url) {
            return g.clone();
        }
        self.glows.insert(url.to_string(), None);
        let (url, tx, ctx) = (url.to_string(), self.gtx.clone(), self.ctx.clone());
        self.pool.push(move || {
            let path = cache_path(&url);
            let bytes = match std::fs::read(&path) {
                Ok(b) => Some(b),
                Err(_) => crate::yt::get_bytes(&url).ok().inspect(|b| {
                    let _ = std::fs::write(&path, b);
                }),
            };
            let _ = tx.send((url, bytes.and_then(|b| Glow::from_bytes(&b))));
            ctx.request_repaint();
        });
        None
    }

    /// The glow of one frame of a storyboard sheet (`col`, `row`, frames `w`×`h` pixels):
    /// the video's colors at that moment. The whole sheet is worked out at once.
    pub fn glow_tile(&mut self, url: &str, col: u32, row: u32, w: u32, h: u32) -> Option<Arc<Glow>> {
        let key = format!("{url}#{col}.{row}");
        if let Some(g) = self.glows.get(&key) {
            return g.clone();
        }
        let sheet = format!("{url}#");
        if self.glows.contains_key(&sheet) {
            return None; // the sheet is on its way
        }
        self.glows.insert(sheet.clone(), None);
        let (url, tx, ctx) = (url.to_string(), self.gtx.clone(), self.ctx.clone());
        self.pool.push(move || {
            let path = cache_path(&url);
            let bytes = match std::fs::read(&path) {
                Ok(b) => Some(b),
                Err(_) => crate::yt::get_bytes(&url).ok().inspect(|b| {
                    let _ = std::fs::write(&path, b);
                }),
            };
            if let Some(img) = bytes.and_then(|b| image::load_from_memory(&b).ok()) {
                for r in 0..img.height() / h.max(1) {
                    for c in 0..img.width() / w.max(1) {
                        let tile = img.crop_imm(c * w, r * h, w, h);
                        let _ = tx.send((format!("{url}#{c}.{r}"), Some(Glow::from_image(&tile))));
                    }
                }
            }
            ctx.request_repaint();
        });
        None
    }

    /// How far `url` has faded in: 0 when it just arrived, 1 after a moment (asks for the
    /// frames in between).
    pub fn fade(&self, url: &str) -> f32 {
        let Some(Entry::Ready(_, _, born)) = self.map.get(url) else { return 1.0 };
        let t = ((self.ctx.input(|i| i.time) - born) / 0.22) as f32;
        if t >= 1.0 {
            return 1.0;
        }
        self.ctx.request_repaint();
        let t = t.max(0.0);
        1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
    }

    /// The texture for `url` if it has already loaded (never asks for it).
    pub fn peek(&mut self, url: &str) -> Option<TextureHandle> {
        let frame = self.frame;
        match self.map.get_mut(url) {
            Some(Entry::Ready(t, used, _)) => {
                *used = frame;
                Some(t.clone())
            }
            _ => None,
        }
    }

    /// There's no such picture, or not right now (false again once it's time for another try).
    pub fn failed(&self, url: &str) -> bool {
        matches!(self.map.get(url), Some(Entry::Failed(again)) if again.is_none_or(|t| t > Instant::now()))
    }

    /// Call once per frame: uploads finished images and frees ones off screen for a while.
    pub fn poll(&mut self) {
        self.frame += 1;
        while let Ok((url, g)) = self.grx.try_recv() {
            if self.glows.len() > 300 {
                self.glows.retain(|_, g| g.is_none());
            }
            self.glows.insert(url, g.map(Arc::new));
        }
        let now = self.ctx.input(|i| i.time);
        while let Ok((url, got)) = self.rx.try_recv() {
            let e = match got {
                Got::Image(img) => Entry::Ready(self.ctx.load_texture(&url, img, TextureOptions::LINEAR), self.frame, now),
                Got::Nothing => Entry::Failed(None),
                Got::Offline => {
                    // (a frame then, so that what's still on screen asks again)
                    self.ctx.request_repaint_after(RETRY + Duration::from_millis(50));
                    Entry::Failed(Some(Instant::now() + RETRY))
                }
                // asked for again if it's (back) on screen
                Got::Dropped => {
                    self.map.remove(&url);
                    self.ctx.request_repaint();
                    continue;
                }
            };
            self.map.insert(url, e);
        }
        // each thumbnail is ~0.25 MB of pixels: keep about two screenfuls, drop what's been
        // off screen for a little while (it reloads from the disk cache when scrolled back)
        let ready = self.map.values().filter(|e| matches!(e, Entry::Ready(..))).count();
        if ready > 60 {
            let frame = self.frame;
            self.map.retain(|_, e| match e {
                Entry::Ready(_, used, _) => frame - *used < 30,
                Entry::Loading => true,
                Entry::Failed(_) => true,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Images whose pool has no threads: requests stay in its queue.
    fn images() -> Images {
        Images::new(&egui::Context::default(), Pool::new(0))
    }

    fn queued(im: &Images) -> usize {
        im.pool.q.0.lock().unwrap().len()
    }

    #[test]
    fn a_dropped_request_is_asked_for_again() {
        let mut im = images();
        for i in 0..301 {
            im.get(&format!("test:{i}"), 10);
        }
        assert_eq!(queued(&im), 300);
        im.poll();
        assert!(!im.map.contains_key("test:0") && im.map.contains_key("test:1"));
        im.get("test:0", 10);
        assert!(matches!(im.map.get("test:0"), Some(Entry::Loading)));
    }

    #[test]
    fn a_failed_connection_is_tried_again_later() {
        let mut im = images();
        im.tx.send(("test:a".into(), Got::Offline)).unwrap();
        im.poll();
        im.get("test:a", 10);
        assert!(im.failed("test:a") && queued(&im) == 0, "not at once");
        im.map.insert("test:a".into(), Entry::Failed(Some(Instant::now())));
        assert!(!im.failed("test:a"));
        im.get("test:a", 10);
        assert_eq!(queued(&im), 1);
    }

    #[test]
    fn a_missing_picture_stays_missing() {
        let mut im = images();
        im.tx.send(("test:a".into(), Got::Nothing)).unwrap();
        im.poll();
        im.get("test:a", 10);
        assert!(im.failed("test:a") && queued(&im) == 0);
        assert!(!passing("HTTP 404") && !passing("HTTP 204"));
        assert!(passing("HTTP 503") && passing("HTTP 429") && passing("io: Connection refused"));
    }
}
