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
    next_repaint: Option<Instant>,
    /// one refresh of the window's monitor: animations repaint at this pace, not flat out
    frame_interval: Duration,
    frame_start: Instant,
    clear_color: u32,
    script: Option<Script>,
}

/// For automated testing only: `YT_SCRIPT="secs:step;secs:step;..."` feeds input to the UI at
/// those times (seconds after start), since synthetic clicks from another process don't reach
/// an unfocused window. Steps: `c:x,y` click, `r:x,y` right click, `m:x,y` move, `w:dy` wheel
/// (points), `d:x,y` / `u:x,y` press / let go (for drags), `k:Key` or `k:ctrl+Key` key press, `t:text` typing, `q` quit. Every step is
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
    fn feed(&mut self, ev: &mut Vec<egui::Event>) -> bool {
        use egui::{Event, Modifiers, PointerButton, pos2};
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
                    "c" | "r" => {
                        let p = xy();
                        let b = if kind == "c" { PointerButton::Primary } else { PointerButton::Secondary };
                        ev.push(Event::PointerMoved(p));
                        ev.push(Event::PointerButton { pos: p, button: b, pressed: true, modifiers: Modifiers::NONE });
                        self.release = Some((p, b));
                    }
                    "m" => ev.push(Event::PointerMoved(xy())),
                    // press and hold / let go (drags: `d`, then `m` steps, then `u`)
                    "d" | "u" => {
                        let p = xy();
                        ev.push(Event::PointerMoved(p));
                        ev.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: kind == "d", modifiers: Modifiers::NONE });
                    }
                    "w" => ev.push(Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, arg.parse().unwrap_or(0.0)),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    }),
                    "k" => {
                        let (mods, name) = match arg.strip_prefix("ctrl+") {
                            Some(n) => (Modifiers::CTRL, n),
                            None => (Modifiers::NONE, arg),
                        };
                        if let Some(key) = egui::Key::from_name(name) {
                            for pressed in [true, false] {
                                ev.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods });
                            }
                        }
                    }
                    "t" => ev.push(Event::Text(arg.to_string())),
                    "q" => std::process::exit(0),
                    _ => {}
                }
            }
        }
        self.pending()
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
        next_repaint: None,
        frame_interval: Duration::from_micros(16_667),
        frame_start: Instant::now(),
        clear_color: 0,
        script: Script::from_env(),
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
            if s.feed(&mut raw.events) {
                let t = Instant::now() + Duration::from_millis(50);
                self.next_repaint = Some(self.next_repaint.map_or(t, |n| n.min(t)));
            }
        }

        let t_ui = Instant::now();
        let mut full = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx());
            app.ui(ui);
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
                    let mut target = Target { buf: &mut buf, w: size.width as usize, h: size.height as usize };
                    raster::clear(&mut target, self.clear_color);
                    raster::paint(&mut target, &self.textures, &prims, full.pixels_per_point);
                    raster_time = t1.elapsed();
                    let _ = buf.present();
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
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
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
        if delay.is_zero() {
            gfx.window.request_redraw();
        } else if delay < Duration::from_secs(3600 * 24) {
            let t = Instant::now() + delay;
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
