//! Minimal native runner: winit window + egui-winit input + CPU rendering via softbuffer (GDI).
//! Replaces eframe so that no OpenGL/Direct3D driver gets loaded into the process.

use crate::raster::{self, Target, Textures};
use egui::{ViewportBuilder, ViewportId};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

pub trait App {
    /// Non-UI work (draining channels, timers). Called before every `ui`.
    fn logic(&mut self, ctx: &egui::Context);
    fn ui(&mut self, ui: &mut egui::Ui);
    fn on_exit(&mut self) {}
    /// Parts of this frame (points) wanted back as see-through pixels, to show over the video.
    fn overlays(&mut self) -> Vec<egui::Rect> {
        vec![]
    }
    /// Those parts: where (pixels in the window: x, y, w, h) and premultiplied BGRA. Called
    /// after every painted frame, with nothing when no part was wanted.
    fn overlay_pixels(&mut self, _parts: Vec<([i32; 4], Vec<u8>)>) {}
    /// Parts of the window (pixels: x, y, w, h) whose drawn pixels are wanted back as they are.
    fn corners(&mut self) -> Vec<[i32; 4]> {
        vec![]
    }
    /// Those parts' pixels (0RGB). Called before `overlay_pixels`.
    fn corner_pixels(&mut self, _parts: Vec<Vec<u32>>) {}
}

enum UserEvent {
    Repaint(Duration),
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    state: egui_winit::State,
    info: egui::ViewportInfo,
}

struct Runner<A: App, F: FnOnce(&egui::Context) -> A> {
    ctx: egui::Context,
    builder: ViewportBuilder,
    make: Option<F>,
    app: Option<A>,
    gfx: Option<Gfx>,
    textures: Textures,
    /// what's on screen, to repaint only what changes (the clock ticks, the rest stands still)
    drawn: Damage,
    next_repaint: Option<Instant>,
    /// one refresh of the window's monitor: animations repaint at this pace, not flat out
    frame_interval: Duration,
    frame_start: Instant,
    clear_color: u32,
    script: Option<Script>,
    autoscroll: crate::autoscroll::AutoScroll,
}

/// For automated testing only: `YT_SCRIPT="secs:step;secs:step;..."` feeds input to the UI at
/// those times (seconds after start), since synthetic clicks from another process don't reach
/// an unfocused window. Steps: `c:x,y` click, `r:x,y` right click, `b:x,y` middle click, `m:x,y`
/// move, `w:dy` wheel (points), `d:x,y` / `u:x,y` press / let go (for drags; `bd` / `bu` with the
/// middle button), `k:Key`, `k:ctrl+Key` or `k:shift+Key` key press, `t:text` typing, `v:text`
/// pasting, `f:path` a dropped file, `q` quit. Every step is
/// written to `YT_SCRIPT_LOG` (if set) with the time it ran, to line screenshots up with.
struct Script {
    start: Instant,
    steps: std::collections::VecDeque<(f64, String)>,
    release: Option<(egui::Pos2, egui::PointerButton)>,
    log: Option<std::path::PathBuf>,
}

impl Script {
    fn from_env() -> Option<Script> {
        let v = std::env::var("YT_SCRIPT").ok()?;
        let steps = v
            .split(';')
            .filter_map(|s| {
                let (t, step) = s.trim().split_once(':')?;
                Some((t.trim().parse::<f64>().ok()?, step.to_string()))
            })
            .collect();
        Some(Script { start: Instant::now(), steps, release: None, log: std::env::var_os("YT_SCRIPT_LOG").map(Into::into) })
    }

    fn pending(&self) -> bool {
        !self.steps.is_empty() || self.release.is_some()
    }

    /// Adds this frame's scripted events; true while more are to come.
    fn feed(&mut self, raw: &mut egui::RawInput) -> bool {
        use egui::{Event, Modifiers, PointerButton, pos2};
        let ev = &mut raw.events;
        if let Some((p, b)) = self.release.take() {
            ev.push(Event::PointerButton { pos: p, button: b, pressed: false, modifiers: Modifiers::NONE });
            return self.pending();
        }
        let now = self.start.elapsed().as_secs_f64();
        if let Some((t, _)) = self.steps.front() {
            if *t <= now {
                let (_, step) = self.steps.pop_front().unwrap();
                if let Some(path) = &self.log {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                        let _ = writeln!(f, "{now:.2} {step}");
                    }
                }
                let (kind, arg) = step.split_once(':').unwrap_or((step.as_str(), ""));
                let xy = || {
                    let mut it = arg.split(',').filter_map(|n| n.trim().parse::<f32>().ok());
                    pos2(it.next().unwrap_or(0.0), it.next().unwrap_or(0.0))
                };
                match kind {
                    "c" | "r" | "b" => {
                        let p = xy();
                        let b = match kind {
                            "c" => PointerButton::Primary,
                            "r" => PointerButton::Secondary,
                            _ => PointerButton::Middle,
                        };
                        ev.push(Event::PointerMoved(p));
                        ev.push(Event::PointerButton { pos: p, button: b, pressed: true, modifiers: Modifiers::NONE });
                        self.release = Some((p, b));
                    }
                    "m" => ev.push(Event::PointerMoved(xy())),
                    // press and hold / let go (drags: `d`, then `m` steps, then `u`)
                    "d" | "u" | "bd" | "bu" => {
                        let p = xy();
                        let button = if kind.starts_with('b') { PointerButton::Middle } else { PointerButton::Primary };
                        ev.push(Event::PointerMoved(p));
                        ev.push(Event::PointerButton { pos: p, button, pressed: kind.ends_with('d'), modifiers: Modifiers::NONE });
                    }
                    "w" => ev.push(Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, arg.parse().unwrap_or(0.0)),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    }),
                    "k" => {
                        let (mods, name) = match (arg.strip_prefix("ctrl+"), arg.strip_prefix("shift+")) {
                            // (as winit sends it on Windows: Ctrl is also the command key)
                            (Some(n), _) => (Modifiers::CTRL | Modifiers::COMMAND, n),
                            (_, Some(n)) => (Modifiers::SHIFT, n),
                            _ => (Modifiers::NONE, arg),
                        };
                        if let Some(key) = egui::Key::from_name(name) {
                            for pressed in [true, false] {
                                ev.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods });
                            }
                        }
                    }
                    "t" => ev.push(Event::Text(arg.to_string())),
                    "v" => ev.push(Event::Paste(arg.to_string())),
                    "f" => raw.dropped_files.push(std::sync::Arc::new(TestFile(arg.into()))),
                    "q" => std::process::exit(0),
                    _ => {}
                }
            }
        }
        self.pending()
    }
}

/// A file "dropped" on the window by a test script.
#[derive(Debug)]
struct TestFile(std::path::PathBuf);

impl egui::DroppedFile for TestFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

pub fn run<A: App, F: FnOnce(&egui::Context) -> A>(builder: ViewportBuilder, make: F) -> Result<(), String> {
    let builder = test_placement(builder);
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    let ctx = egui::Context::default();
    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();
    ctx.set_request_repaint_callback(move |info| {
        let _ = proxy.send_event(UserEvent::Repaint(info.delay));
    });
    // Menus, tooltips, drop-downs and checkboxes ease in (frames are cheap and paced to the
    // monitor, so the short bursts of animation frames cost little).
    ctx.all_styles_mut(|s| s.animation_time = 0.14);
    // Draw circles as real geometry instead of sampling pre-rasterized discs from the atlas.
    ctx.tessellation_options_mut(|o| o.prerasterized_discs = false);
    let mut runner = Runner {
        ctx,
        builder,
        make: Some(make),
        app: None,
        gfx: None,
        textures: Textures::default(),
        drawn: Damage::default(),
        next_repaint: None,
        frame_interval: Duration::from_micros(16_667),
        frame_start: Instant::now(),
        clear_color: 0,
        script: Script::from_env(),
        autoscroll: Default::default(),
    };
    event_loop.run_app(&mut runner).map_err(|e| e.to_string())
}

impl<A: App, F: FnOnce(&egui::Context) -> A> Runner<A, F> {
    fn paint(&mut self) {
        let (Some(gfx), Some(app)) = (self.gfx.as_mut(), self.app.as_mut()) else { return };
        let window = gfx.window.clone();
        egui_winit::update_viewport_info(&mut gfx.info, &self.ctx, &window, false);
        self.frame_start = Instant::now();
        let mut raw = gfx.state.take_egui_input(&window);
        raw.viewports.insert(ViewportId::ROOT, gfx.info.clone());
        if let Some(s) = self.script.as_mut() {
            if s.feed(&mut raw) {
                let t = Instant::now() + Duration::from_millis(50);
                self.next_repaint = Some(self.next_repaint.map_or(t, |n| n.min(t)));
            }
        }
        if self.autoscroll.filter(&self.ctx, &mut raw.events) {
            window.request_redraw();
        }

        let t_ui = Instant::now();
        let autoscroll = &self.autoscroll;
        let mut full = self.ctx.run_ui(raw, |ui| {
            autoscroll.scroll(ui.ctx());
            app.logic(ui.ctx());
            app.ui(ui);
            autoscroll.show(ui.ctx());
        });

        gfx.state.handle_platform_output(&window, full.platform_output);
        let mut repaint_delay = Duration::MAX;
        for (id, out) in full.viewport_output {
            if id != ViewportId::ROOT {
                continue;
            }
            let mut actions = vec![];
            egui_winit::process_viewport_commands(&self.ctx, &mut gfx.info, out.commands, &window, &mut actions);
            repaint_delay = out.repaint_delay;
        }

        for (id, deltas) in &full.textures_delta.set {
            for delta in deltas {
                self.textures.set(*id, delta);
                self.drawn.texture_changed(*id, delta.pos.is_none());
            }
        }

        let ui_time = t_ui.elapsed();
        let t0 = Instant::now();
        let (mut tess_time, mut raster_time) = (Duration::ZERO, Duration::ZERO);
        let size = window.inner_size();
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            let prims = self.ctx.tessellate(full.shapes, full.pixels_per_point);
            tess_time = t0.elapsed();
            if gfx.surface.resize(w, h).is_ok() {
                if let Ok(mut buf) = gfx.surface.buffer_mut() {
                    let t1 = Instant::now();
                    let (w, h) = (size.width as usize, size.height as usize);
                    let parts = self.drawn.update(&prims, full.pixels_per_point, w, h, buf.age() == 1);
                    let mut piece: Vec<u32> = vec![];
                    for [x0, y0, x1, y1] in &parts {
                        let (pw, ph) = (x1 - x0, y1 - y0);
                        piece.clear();
                        piece.resize(pw * ph, self.clear_color);
                        raster::paint_region(&mut Target { buf: &mut piece, w: pw, h: ph }, &self.textures, &prims, full.pixels_per_point, [*x0 as f32, *y0 as f32]);
                        for y in 0..ph {
                            let at = (y0 + y) * w + x0;
                            buf[at..at + pw].copy_from_slice(&piece[y * pw..(y + 1) * pw]);
                        }
                    }
                    raster_time = t1.elapsed();
                    let at = |x: i32, y: i32| if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h { buf[y as usize * w + x as usize] } else { self.clear_color };
                    let corners = app.corners().into_iter().map(|[x, y, cw, ch]| (y..y + ch).flat_map(|y| (x..x + cw).map(move |x| (x, y))).map(|(x, y)| at(x, y)).collect()).collect();
                    app.corner_pixels(corners);
                    if SHOW_ALL.swap(false, std::sync::atomic::Ordering::Relaxed) || self.drawn.shown.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                        self.drawn.shown = Some(Instant::now());
                        let _ = buf.present();
                    } else if !parts.is_empty() {
                        let rect = |r: &[usize; 4]| softbuffer::Rect {
                            x: r[0] as u32,
                            y: r[1] as u32,
                            width: NonZeroU32::new((r[2] - r[0]) as u32).unwrap_or(NonZeroU32::MIN),
                            height: NonZeroU32::new((r[3] - r[1]) as u32).unwrap_or(NonZeroU32::MIN),
                        };
                        let _ = buf.present_with_damage(&parts.iter().map(rect).collect::<Vec<_>>());
                    }
                }
            }
            let parts = app
                .overlays()
                .into_iter()
                .filter_map(|r| see_through(&self.textures, &prims, full.pixels_per_point, r, size.width, size.height))
                .collect();
            app.overlay_pixels(parts);
        }

        if std::env::var_os("YT_TRACE").is_some() {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::store::data_dir().join("trace.log")) {
                let _ = writeln!(f, "{}x{} ui {:.1} tess {:.1} raster {:.1} total {:.1}", size.width, size.height, ui_time.as_secs_f64() * 1e3, tess_time.as_secs_f64() * 1e3, raster_time.as_secs_f64() * 1e3, (ui_time + t0.elapsed()).as_secs_f64() * 1e3);
            }
        }
        for id in &full.textures_delta.free {
            self.textures.free(*id);
        }
        full.textures_delta.clear();

        // animating: the next frame on the monitor's next refresh, not flat out (input events
        // still repaint at once)
        if repaint_delay < Duration::from_secs(3600 * 24) {
            let t = self.frame_start + repaint_delay.max(self.frame_interval);
            if Instant::now() >= t {
                window.request_redraw();
            } else {
                self.next_repaint = Some(self.next_repaint.map_or(t, |n| n.min(t)));
            }
        }
    }

    fn update_frame_interval(&mut self) {
        let Some(gfx) = &self.gfx else { return };
        let hz = gfx.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or(60_000);
        self.frame_interval = Duration::from_micros(1_000_000_000 / u64::from(hz.clamp(30_000, 500_000)));
    }
}

impl<A: App, F: FnOnce(&egui::Context) -> A> ApplicationHandler<UserEvent> for Runner<A, F> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let window = match egui_winit::create_window(&self.ctx, el, &self.builder) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("failed to create window: {e}");
                el.exit();
                return;
            }
        };
        set_main_window(&window);
        crate::frame::install(HWND.load(std::sync::atomic::Ordering::Relaxed), &self.ctx);
        // where it was last time (tests place it themselves)
        if std::env::var_os("UI_TEST_POS").is_none() {
            crate::sys::restore_placement();
        }
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface");
        let state = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            el,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(8192),
        );
        let mut info = egui::ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &self.ctx, &window, true);
        if let Some(make) = self.make.take() {
            self.app = Some(make(&self.ctx));
        }
        window.request_redraw();
        self.gfx = Some(Gfx { window, surface, state, info });
        self.update_frame_interval();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if let WindowEvent::Moved(_) = event {
            // maybe onto a monitor with another refresh rate
            self.update_frame_interval();
        }
        let Some(gfx) = self.gfx.as_mut() else { return };
        match &event {
            WindowEvent::RedrawRequested => {
                self.paint();
                return;
            }
            WindowEvent::CloseRequested => {
                if let Some(app) = self.app.as_mut() {
                    app.on_exit();
                }
                el.exit();
                return;
            }
            WindowEvent::Focused(_) | WindowEvent::Occluded(_) => SHOW_ALL.store(true, std::sync::atomic::Ordering::Relaxed),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                SHOW_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
                gfx.window.request_redraw();
            }
            _ => {}
        }
        let resp = gfx.state.on_window_event(&gfx.window, &event);
        if resp.repaint {
            gfx.window.request_redraw();
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, event: UserEvent) {
        let UserEvent::Repaint(delay) = event;
        let Some(gfx) = self.gfx.as_ref() else { return };
        // (never sooner than the monitor's next refresh: an animation asks on every frame)
        let t = (Instant::now() + delay.min(Duration::from_secs(3600 * 24))).max(self.frame_start + self.frame_interval);
        if t <= Instant::now() {
            gfx.window.request_redraw();
        } else if delay < Duration::from_secs(3600 * 24) {
            self.next_repaint = Some(self.next_repaint.map_or(t, |n| n.min(t)));
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.next_repaint {
            Some(t) if Instant::now() >= t => {
                self.next_repaint = None;
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
                el.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// Set when the next frame must be put on screen whole, not just what changed: the video
/// window moved or went away, so what was under it shows again.
pub static SHOW_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Finds what changed between frames: the seek bar and hover effects move while the rest of the
/// window stands still, and drawing only that keeps the CPU idle.
#[derive(Default)]
struct Damage {
    /// per mesh of the last frame: a hash of it, and where it was (pixels)
    last: Vec<(u64, [usize; 4])>,
    size: (usize, usize),
    /// counts up when a texture's pixels are replaced
    versions: std::collections::HashMap<egui::TextureId, u64>,
    /// when the whole window was last put on screen
    shown: Option<Instant>,
}

impl Damage {
    fn texture_changed(&mut self, id: egui::TextureId, whole: bool) {
        // (glyphs are only ever added to the font's: what's drawn with it stays right)
        if whole || !matches!(id, egui::TextureId::Managed(0)) {
            *self.versions.entry(id).or_default() += 1;
        }
    }

    /// The parts to draw again: x0, y0, x1, y1. `kept`: the buffer still has the last frame.
    fn update(&mut self, prims: &[egui::ClippedPrimitive], ppp: f32, w: usize, h: usize, kept: bool) -> Vec<[usize; 4]> {
        let new: Vec<(u64, [usize; 4])> = prims.iter().filter_map(|p| self.mesh(p, ppp, w, h)).collect();
        let old = std::mem::replace(&mut self.last, new);
        let new = &self.last;
        if !kept || std::mem::replace(&mut self.size, (w, h)) != (w, h) {
            self.size = (w, h);
            return vec![[0, 0, w, h]];
        }
        let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let rest = old.len().min(new.len()) - same;
        let tail = old.iter().rev().zip(new.iter().rev()).take(rest).take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[same..old.len() - tail], &new[same..new.len() - tail]);
        let mut parts: Vec<[usize; 4]> = vec![];
        // the same number of meshes: compare them one by one, else all of them changed
        let pairwise = old.len() == new.len();
        for i in 0..old.len().max(new.len()) {
            if pairwise && old[i] == new[i] {
                continue;
            }
            for r in [old.get(i), new.get(i)].into_iter().flatten().map(|m| m.1) {
                add_part(&mut parts, r);
            }
        }
        if parts.len() > 12 {
            let all = parts.iter().fold([w, h, 0, 0], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])]);
            return vec![all];
        }
        parts
    }

    fn mesh(&self, p: &egui::ClippedPrimitive, ppp: f32, w: usize, h: usize) -> Option<(u64, [usize; 4])> {
        let egui::epaint::Primitive::Mesh(m) = &p.primitive else { return None };
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut add = |v: u64| hash = (hash.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
        let two = |a: f32, b: f32| (a.to_bits() as u64) << 32 | b.to_bits() as u64;
        add(match m.texture_id {
            egui::TextureId::Managed(i) => i,
            egui::TextureId::User(i) => !i,
        });
        add(self.versions.get(&m.texture_id).copied().unwrap_or(0));
        add(two(p.clip_rect.min.x, p.clip_rect.min.y));
        add(two(p.clip_rect.max.x, p.clip_rect.max.y));
        let mut b = egui::Rect::NOTHING;
        for v in &m.vertices {
            b.extend_with(v.pos);
            add(two(v.pos.x, v.pos.y));
            add(two(v.uv.x, v.uv.y));
            add(u32::from_le_bytes(v.color.to_array()) as u64);
        }
        for i in m.indices.chunks(2) {
            add((i[0] as u64) << 32 | i.get(1).copied().unwrap_or(0) as u64);
        }
        let r = b.intersect(p.clip_rect);
        if !r.is_positive() {
            return None;
        }
        let px = |v: f32, max: usize| v.clamp(0.0, max as f32) as usize;
        let r = [px((r.left() * ppp).floor() - 1.0, w), px((r.top() * ppp).floor() - 1.0, h), px((r.right() * ppp).ceil() + 1.0, w), px((r.bottom() * ppp).ceil() + 1.0, h)];
        (r[0] < r[2] && r[1] < r[3]).then_some((hash, r))
    }
}

/// Adds a part, joined with the ones it overlaps.
fn add_part(parts: &mut Vec<[usize; 4]>, mut r: [usize; 4]) {
    while let Some(i) = parts.iter().position(|p| p[0] <= r[2] && r[0] <= p[2] && p[1] <= r[3] && r[1] <= p[3]) {
        let p = parts.swap_remove(i);
        r = [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[2]), r[3].max(p[3])];
    }
    parts.push(r);
}

/// The main window's HWND, for embedding the video player as a child window.
pub static HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn set_main_window(window: &Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(h) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = h.as_raw() {
            let hwnd = w.hwnd.get();
            HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
            // keep our CPU-drawn frames from painting over the embedded video window
            unsafe {
                use windows_sys::Win32::UI::WindowsAndMessaging::*;
                let style = GetWindowLongPtrW(hwnd as _, GWL_STYLE);
                SetWindowLongPtrW(hwnd as _, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
            }
        }
    }
}

/// For automated testing only: `UI_TEST_POS=x,y` opens the window at that screen point
/// (e.g. on a second monitor) without taking focus, so tests don't get in the way.
fn test_placement(builder: ViewportBuilder) -> ViewportBuilder {
    let Ok(v) = std::env::var("UI_TEST_POS") else { return builder };
    let mut it = v.split(',').filter_map(|n| n.trim().parse::<f32>().ok());
    let builder = match (it.next(), it.next()) {
        (Some(x), Some(y)) => builder.with_position(egui::pos2(x, y)).with_active(false),
        _ => builder,
    };
    let Ok(v) = std::env::var("UI_TEST_SIZE") else { return builder };
    let mut it = v.split(',').filter_map(|n| n.trim().parse::<f32>().ok());
    match (it.next(), it.next()) {
        (Some(w), Some(h)) => builder.with_inner_size([w, h]),
        _ => builder,
    }
}

/// Draws part `r` (points) of the frame on black and on white: where they differ, it's
/// see-through. Gives the part as premultiplied BGRA, the way mpv's overlays want it.
fn see_through(textures: &Textures, prims: &[egui::ClippedPrimitive], ppp: f32, r: egui::Rect, win_w: u32, win_h: u32) -> Option<([i32; 4], Vec<u8>)> {
    let x0 = (r.left() * ppp).round().clamp(0.0, win_w as f32) as usize;
    let y0 = (r.top() * ppp).round().clamp(0.0, win_h as f32) as usize;
    let x1 = (r.right() * ppp).round().clamp(0.0, win_w as f32) as usize;
    let y1 = (r.bottom() * ppp).round().clamp(0.0, win_h as f32) as usize;
    let (w, h) = (x1.checked_sub(x0)?, y1.checked_sub(y0)?);
    if w == 0 || h == 0 {
        return None;
    }
    let origin = [x0 as f32, y0 as f32];
    let mut black = vec![0u32; w * h];
    let mut white = vec![0x00ff_ffffu32; w * h];
    raster::paint_region(&mut Target { buf: &mut black, w, h }, textures, prims, ppp, origin);
    raster::paint_region(&mut Target { buf: &mut white, w, h }, textures, prims, ppp, origin);
    let mut out = Vec::with_capacity(w * h * 4);
    for (b, wh) in black.iter().zip(&white) {
        let ch = |v: u32, s: u32| (v >> s) & 0xff;
        // how much of the white shows through, averaged over the channels
        let through = (0..3).map(|i| ch(*wh, i * 8).saturating_sub(ch(*b, i * 8))).sum::<u32>() / 3;
        let a = 255 - through.min(255);
        // drawn on black, the color already is premultiplied
        out.extend_from_slice(&[ch(*b, 0).min(a) as u8, ch(*b, 8).min(a) as u8, ch(*b, 16).min(a) as u8, a as u8]);
    }
    Some(([x0 as i32, y0 as i32, w as i32, h as i32], out))
}
