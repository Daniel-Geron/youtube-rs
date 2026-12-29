//! The video player: mpv running as a child window inside ours (`--wid`), controlled over
//! its JSON IPC pipe. mpv decodes on the GPU. Streams come straight from YouTube's iOS API
//! (`streams`, ~0.3 s) and, when that fails, from yt-dlp (~4 s); either way there are no ads.
//! SponsorBlock skipping happens here, right when playback reaches a segment.

use crate::ext::{SegAction, Segment};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, Default)]
pub struct Chapter {
    pub time: f64,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct Skip {
    pub seg: Segment,
    pub at: Instant,
}

#[derive(Debug, Default)]
pub struct State {
    pub video_id: String,
    pub time: f64,
    /// where the video was opened at, until its first frame (`time` says 0 before that)
    opened_at: Option<f64>,
    pub duration: f64,
    pub paused: bool,
    pub speed: f64,
    pub volume: f64,
    pub muted: bool,
    pub eof: bool,
    /// between `load` and the first frame
    pub loading: bool,
    pub buffering: bool,
    pub cache_end: f64,
    pub chapters: Vec<Chapter>,
    pub has_subs: bool,
    pub subs_on: bool,
    /// the caption files mpv has (track id, url), and the one shown
    pub sub_files: Vec<(i64, String)>,
    pub sid: Option<i64>,
    /// the caption language you picked (video, language, name), kept when the video reloads
    chosen_sub: Option<(String, String, String)>,
    pub error: Option<String>,
    /// how long the stream lookup took (for YT_TRACE's startup.log)
    lookup: Option<Duration>,
    pub last_log_error: String,
    /// why our own stream lookup failed (yt-dlp's answer, which says why; mpv's run of it only
    /// says that it failed)
    resolve_error: String,
    pub size: (i64, i64),
    pub segments: Vec<(Segment, SegAction)>,
    pub skipped: Vec<usize>,
    pub last_skip: Option<Skip>,
    /// muted by a SponsorBlock "mute" segment (so we unmute afterwards)
    pub sb_muted: bool,
    pub loops: bool,
    pub ended_count: u64,
    /// playing direct stream URLs (not through yt-dlp)
    pub fast: bool,
    /// a live stream playing from its beginning (seekable), not at the live edge
    pub from_start: bool,
    /// a live stream (as far as we know)
    pub live: bool,
    /// yt-dlp format string, for the fallback
    pub ytdl_format: String,
    /// the stream preferences it was opened with (to look the streams up again)
    pub pref: Option<crate::streams::Pref>,
    /// the direct streams already failed once and were looked up again
    pub relooked: bool,
    /// captions to add once the file is loaded (fast path)
    pub pending_subs: Vec<(String, String, String, bool)>,
    /// all of them (to add again when the watchdog reopens the file)
    pub all_subs: Vec<(String, String, String, bool)>,
    pub want_subs: bool,
    /// chapters from the description, when the stream has none
    pub desc_chapters: Vec<Chapter>,
    pub load_seq: u64,
    pub load_started: Option<Instant>,
    /// mpv started opening the file of the current `load` (earlier events are the old file's)
    pub file_started: bool,
    /// how long the last video took from `load` to its first frame
    pub startup: Option<Duration>,
    /// a seek mpv is still doing (since when): one at a time, or quick seeks pile up in mpv
    /// and finish out of order (jumping back to an old spot, audio and video far apart)
    seeking: Option<Instant>,
    /// where to seek once the current seek is done (the latest asked for meanwhile)
    seek_next: Option<f64>,
    /// where the seek in progress goes
    seek_sent: f64,
}

impl State {
    /// Where to go on from when the video is opened again: also right while it's still loading,
    /// or when it failed to.
    pub fn resume_at(&self) -> f64 {
        self.opened_at.unwrap_or(self.time)
    }
}

/// How long a seek may take before we stop waiting for mpv to say it's done.
const SEEK_WAIT: Duration = Duration::from_secs(4);

pub struct Player {
    child: Option<Child>,
    host: HWND,
    cmd: Sender<Value>,
    pub state: Arc<Mutex<State>>,
    /// the window has a shape (holes cut out of it)
    cut: bool,
    placed: Option<([i32; 4], Vec<[i32; 4]>)>,
    pub started: bool,
    wake: Option<Wake>,
    /// (video load the memory was last trimmed for, when)
    trimmed: (u64, Option<Instant>),
    /// the over-the-video animation playing (a newer one cancels it)
    bezel_gen: Arc<std::sync::atomic::AtomicU64>,
    /// seconds seeked by quick repeats, and when last: "20 seconds" after two presses
    seek_sum: std::cell::Cell<(f64, Option<Instant>)>,
    /// the pictures shown over the video (full screen's bars, its rounded corners): per overlay, what's shown
    /// (a hash of place + pixels) and how many times its file was written
    overlays: [(Option<u64>, u32); 6],
    /// full screen on a screen of another shape: the screen's aspect ratio the video is
    /// padded out to, with its blurred colors in the bars (see `fill`)
    filled: Option<f64>,
    /// the picture is stretched to the window (see `stretch`)
    stretched: bool,
}

unsafe impl Send for Player {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn host_window(parent: isize) -> HWND {
    unsafe {
        let class = wide("YoutubeRsVideoHost");
        let hinst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(DefWindowProcW);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        wc.hbrBackground = GetStockObject(BLACK_BRUSH) as _;
        RegisterClassW(&wc);
        // WS_DISABLED: mouse and keyboard input go to our main window, not to mpv, so all
        // shortcuts (and the mouse wheel for volume) are handled in one place.
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_DISABLED | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            16,
            9,
            parent as HWND,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    }
}

/// Puts mpv in a job object that closes with our process, so mpv never outlives the app
/// (even if the app crashes or is killed).
pub fn kill_with_us(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32);
        AssignProcessToJobObject(job, child.as_raw_handle() as _);
        // the job handle stays open until the process exits
    }
}

fn open_pipe(name: &str) -> Option<std::fs::File> {
    // up to 15 s: mpv is ~125 MB, and its first start after an update or reboot can wait
    // that long on the disk and the virus scanner
    for _ in 0..375 {
        if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(name) {
            return Some(f);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    None
}

pub struct Options {
    pub captions: bool,
    pub volume: f64,
    pub speed: f64,
    pub hwdec: bool,
    pub screenshot_dir: std::path::PathBuf,
}

impl Player {
    /// Creates the (hidden) video window. mpv itself starts on the first `load`.
    pub fn new(parent: isize) -> Player {
        let (tx, _rx) = channel();
        Player {
            child: None,
            host: host_window(parent),
            cmd: tx,
            state: Arc::new(Mutex::new(State { speed: 1.0, volume: 80.0, ..Default::default() })),
            placed: None,
            started: false,
            wake: None,
            trimmed: (0, None),
            bezel_gen: Default::default(),
            seek_sum: std::cell::Cell::new((0.0, None)),
            overlays: [(None, 0); 6],
            stretched: false,
            cut: false,
            filled: None,
        }
    }

    /// Plays one of the little animations over the video (see `bezel`).
    pub fn bezel(&self, b: crate::bezel::Bezel) {
        if !self.started {
            return;
        }
        let mut rc = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(self.host, &mut rc) } == 0 || unsafe { IsWindowVisible(self.host) } == 0 {
            return;
        }
        crate::bezel::show(&self.cmd, &self.bezel_gen, (rc.right - rc.left, rc.bottom - rc.top), b);
    }

    pub fn toggle_mute(&self) {
        self.command(json!(["cycle", "mute"]));
        let (v, muted) = self.snapshot(|s| (s.volume, s.muted));
        self.bezel(crate::bezel::Bezel::Volume(v, !muted));
    }

    fn start(&mut self, opts: &Options, wake: Wake) -> Result<(), String> {
        self.wake = Some(wake.clone());
        self.filled = None;
        let mpv = crate::tools::mpv().ok_or("mpv isn't installed (winget install shinchiro.mpv).")?;
        let pipe = format!(r"\\.\pipe\youtube-rs-{}", std::process::id());
        let mut cmd = Command::new(mpv);
        cmd.arg(format!("--wid={}", self.host as isize))
            .arg(format!("--input-ipc-server={pipe}"))
            .args([
                "--config=no",
                "--terminal=no",
                "--idle=yes",
                "--force-window=yes",
                "--keep-open=yes",
                "--osc=no",
                "--input-default-bindings=no",
                "--input-vo-keyboard=no",
                "--input-cursor=no",
                "--cursor-autohide=no",
                "--osd-bar=no",
                "--osd-on-seek=no",
                "--osd-align-x=left",
                "--osd-align-y=top",
                "--osd-margin-x=14",
                "--osd-margin-y=12",
                "--osd-font=Segoe UI Semibold",
                "--osd-font-size=26",
                "--osd-border-size=1.5",
                "--osd-duration=1400",
                "--background-color=#000000",
                "--cache=yes",
                // live streams from the start are a playlist file of web segments
                "--demuxer-lavf-o=protocol_whitelist=[file,http,https,tls,tcp,crypto,data]",
                // ~30 s ahead at 1080p is plenty with YouTube's fast servers; more is just memory
                "--demuxer-max-bytes=20MiB",
                "--demuxer-max-back-bytes=6MiB",
                // only the yt-dlp script is used (the fallback); the rest would each hold memory
                "--load-stats-overlay=no",
                "--load-console=no",
                "--load-auto-profiles=no",
                "--load-select=no",
                "--load-commands=no",
                "--load-positioning=no",
                "--load-context-menu=no",
                // start as soon as a little is buffered; YouTube's servers are fast
                "--cache-secs=30",
                "--demuxer-readahead-secs=12",
                "--network-timeout=12",
                "--hr-seek=yes",
                // with separate video and audio streams, mpv's initial A/V sync sometimes never
                // finishes (the first frame shows, then nothing plays)
                "--initial-audio-sync=no",
                // YouTube's servers refuse open-ended requests for many streams; ask in 10 MiB
                // pieces like yt-dlp does
                "--curl-max-request-size=10MiB",
                "--screenshot-format=png",
                "--sub-font=Segoe UI Semibold",
                "--sub-font-size=40",
                "--sub-border-size=2.5",
                "--slang=en,eng,he,iw",
                "--sid=no",
                "--audio-display=no",
                // the app shows its own (media.rs): mpv's say "mpv.exe" and the stream's URL
                "--media-controls=no",
            ])
            // tracing on a PC without a sound device (the test VM): keep audio going on a
            // silent output, so audio/video sync can still be seen in seek.log
            .args(std::env::var_os("YT_TRACE").map(|_| "--ao=wasapi,null"))
            .arg(format!("--hwdec={}", if opts.hwdec { "auto-safe" } else { "no" }))
            .arg(format!("--volume={}", opts.volume))
            .arg(format!("--speed={}", opts.speed))
            .arg(format!("--screenshot-directory={}", opts.screenshot_dir.display()));
        // direct stream URLs never go through yt-dlp (if one fails, we fall back ourselves)
        // (and yt-dlp, when mpv runs it itself, only opens the formats it picked: much faster)
        let mut script_opts = vec!["ytdl_hook-exclude=googlevideo%.com".to_string(), "ytdl_hook-all_formats=no".to_string()];
        if let Some(ytdlp) = crate::tools::ytdlp() {
            script_opts.push(format!("ytdl_hook-ytdl_path={}", ytdlp.display()));
        }
        cmd.arg(format!("--script-opts={}", script_opts.join(",")));
        // one option per -append, so values may contain commas
        let mut raw = vec!["sub-langs=en.*,he.*,iw.*".to_string(), "write-auto-subs=".into()];
        if let Some(js) = crate::tools::js_runtime() {
            raw.push(format!("js-runtimes={js}"));
        }
        if let Some(c) = crate::auth::tool_cookie_file("mpv") {
            raw.push(format!("cookies={}", c.display()));
        }
        for r in raw {
            cmd.arg(format!("--ytdl-raw-options-append={r}"));
        }
        // testing only: extra mpv options, space separated
        if let Ok(extra) = std::env::var("YT_MPV_ARGS") {
            cmd.args(extra.split_whitespace());
        }
        if std::env::var_os("YT_TRACE").is_some() {
            cmd.arg(format!("--log-file={}", crate::store::cache_dir().join("mpv.log").display()));
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(crate::tools::NO_WINDOW);
        let child = cmd.spawn().map_err(|e| format!("Couldn't start mpv: {e}"))?;
        kill_with_us(&child);
        self.child = Some(child);

        // connecting waits for mpv to be up (~0.2 s): in the background, so the stream lookup
        // runs meanwhile; commands wait in the channel until then
        let (tx, rx) = channel::<Value>();
        self.cmd = tx.clone();
        let state = self.state.clone();
        std::thread::spawn(move || {
            let (Some(events), Some(control)) = (open_pipe(&pipe), open_pipe(&pipe)) else {
                state.lock().unwrap_or_else(|e| e.into_inner()).error = Some("mpv didn't start.".into());
                wake();
                return;
            };
            std::thread::spawn(move || writer(control, rx));
            // its own connection: it asks mpv even when mpv is silent (a frozen picture)
            if let Some(watch) = open_pipe(&pipe) {
                let (state, tx) = (state.clone(), tx.clone());
                std::thread::spawn(move || watchdog(watch, state, tx));
            }
            reader(events, state, tx, wake);
        });
        self.started = true;
        self.overlays = [(None, 0); 6];
        self.stretched = false;
        Ok(())
    }

    /// Shows pictures over the video (premultiplied BGRA, placed in pixels of the video
    /// window): mpv draws them, so they can be see-through, which our window can't be over
    /// mpv's. Ones no longer given are taken away.
    pub fn set_overlays(&mut self, parts: Vec<([i32; 4], Vec<u8>)>) {
        if !self.started {
            return;
        }
        for (i, slot) in self.overlays.iter_mut().enumerate() {
            let id = i + 1;
            let Some(([x, y, w, h], px)) = parts.get(i) else {
                if slot.0.take().is_some() {
                    let _ = self.cmd.send(json!(["overlay-remove", id]));
                }
                continue;
            };
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (x, y, w, h, px).hash(&mut hasher);
            let hash = hasher.finish();
            if slot.0 == Some(hash) {
                continue;
            }
            // mpv reads the file when it gets to the command: several files in turn, so one
            // isn't rewritten while mpv may still be reading it
            slot.1 = slot.1.wrapping_add(1);
            let path = crate::store::cache_dir().join(format!("overlay-{id}-{}.bgra", slot.1 % 8));
            if std::fs::write(&path, px).is_err() {
                continue;
            }
            slot.0 = Some(hash);
            let _ = self.cmd.send(json!(["overlay-add", id, x, y, path.to_string_lossy(), 0, "bgra", w, h, w * 4]));
        }
    }

    pub fn command(&self, args: Value) {
        let _ = self.cmd.send(args);
    }

    pub fn set(&self, prop: &str, v: Value) {
        self.command(json!(["set_property", prop, v]));
    }

    /// Fills the black bars around the video with its own colors, blurred and dimmed (full
    /// screen, when the screen's shape isn't the video's): `aspect` is the screen's, or None
    /// for plain black bars. A shader pads the picture out to that shape, so mpv fills the
    /// whole window with it.
    pub fn fill(&mut self, aspect: Option<f64>) {
        let aspect = aspect.map(|a| (a * 10000.0).round() / 10000.0);
        if aspect == self.filled || !self.started {
            return;
        }
        self.filled = aspect;
        match aspect {
            Some(a) => {
                let path = crate::store::cache_dir().join(format!("fill-{a:.4}.glsl"));
                if std::fs::write(&path, fill_shader(a)).is_err() {
                    return;
                }
                self.command(json!(["change-list", "glsl-shaders", "set", path.to_string_lossy()]));
                self.set("video-aspect-override", json!(a));
            }
            None => {
                self.command(json!(["change-list", "glsl-shaders", "clr", ""]));
                self.set("video-aspect-override", json!(-1));
            }
        }
    }

    /// Stretches the picture to the window: for when their shapes differ by a pixel of
    /// rounding, which would show as a thin black line at one edge.
    pub fn stretch(&mut self, on: bool) {
        if on != self.stretched && self.started {
            self.stretched = on;
            self.set("keepaspect", json!(!on));
        }
    }

    pub fn osd(&self, text: &str) {
        self.command(json!(["show-text", text, 1400]));
    }

    /// Starts playing a video (from `start` seconds): direct streams when YouTube's iOS API
    /// gives playable ones, else through yt-dlp. With a `file`, that plays instead.
    #[allow(clippy::too_many_arguments)]
    pub fn load(&mut self, id: &str, file: Option<&std::path::Path>, start: f64, format: &str, pref: crate::streams::Pref, opts: &Options, segments: Vec<(Segment, SegAction)>, wake: Wake) -> Result<(), String> {
        if !self.started {
            self.start(opts, wake.clone())?;
        }
        let seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // muted by the last video's SponsorBlock segment, not by you: that ends with it
            if st.sb_muted {
                st.muted = false;
                self.set("mute", json!(false));
            }
            let keep = (st.speed, st.volume, st.muted, st.subs_on, st.loops, st.load_seq + 1, st.startup);
            // (the same video again, as after a quality change: its caption language stays)
            let chosen_sub = st.chosen_sub.take().filter(|(v, _, _)| v == id);
            *st = State {
                chosen_sub,
                video_id: id.to_string(),
                opened_at: Some(start),
                loading: true,
                segments,
                ytdl_format: format.to_string(),
                pref: Some(pref.clone()),
                want_subs: opts.captions,
                load_started: Some(Instant::now()),
                ..Default::default()
            };
            (st.speed, st.volume, st.muted, st.subs_on, st.loops, st.load_seq, st.startup) = keep;
            if st.speed == 0.0 {
                st.speed = opts.speed;
            }
            st.load_seq
        };
        // stop the previous video right away instead of letting it play on while we look up
        self.set("pause", json!(true));
        if let Some(f) = file {
            self.set("start", json!(if start > 1.0 { format!("{start:.1}") } else { "none".into() }));
            self.set("audio-files", json!(Vec::<String>::new()));
            self.set("volume-gain", json!(0.0));
            self.command(json!(["loadfile", f.to_string_lossy(), "replace"]));
            self.set("pause", json!(false));
            return Ok(());
        }
        open_streams(self.state.clone(), self.cmd.clone(), wake, seq, id.to_string(), pref, format.to_string(), start, false);
        Ok(())
    }

    /// Turns captions on (the best track) or off.
    pub fn set_captions(&self, on: bool) {
        if on {
            self.command(json!(["cycle", "sub"]));
        } else {
            self.set("sid", json!("no"));
        }
    }

    /// Shows one of the video's caption tracks (language, name, url), loading it first if
    /// mpv doesn't have it yet, or none.
    pub fn show_sub(&self, track: Option<(String, String, String)>) {
        let Some((lang, name, url)) = track else {
            self.set("sid", json!("no"));
            return;
        };
        let have = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.chosen_sub = Some((st.video_id.clone(), lang.clone(), name.clone()));
            st.sub_files.iter().find(|(_, f)| *f == url).map(|(id, _)| *id)
        };
        match have {
            Some(id) => self.set("sid", json!(id)),
            None => self.command(json!(["sub-add", url, "select", name, lang])),
        }
    }

    /// Chapters from the description, shown when the stream itself has none.
    pub fn set_desc_chapters(&self, ch: Vec<(f64, String)>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.desc_chapters = ch.into_iter().map(|(time, title)| Chapter { time, title }).collect();
        if st.chapters.is_empty() {
            st.chapters = st.desc_chapters.clone();
        }
    }

    pub fn set_segments(&self, segs: Vec<(Segment, SegAction)>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.segments = segs;
        st.skipped.clear();
    }

    pub fn stop(&mut self) {
        if self.started {
            self.command(json!(["stop"]));
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.video_id.clear();
        st.loading = false;
        drop(st);
        self.place(None, vec![]);
    }

    /// Quits mpv (when no video is open, so it holds no memory); the next `load` starts it again.
    pub fn shut_down(&mut self) {
        if self.started {
            self.command(json!(["quit"]));
            self.started = false;
            let (tx, _rx) = channel();
            self.cmd = tx;
        }
        if let Some(mut c) = self.child.take() {
            let wake = self.wake.clone();
            std::thread::spawn(move || {
                // give it a moment to quit cleanly
                let mut quit = false;
                for _ in 0..20 {
                    if matches!(c.try_wait(), Ok(Some(_))) {
                        quit = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !quit {
                    let _ = c.kill();
                }
                // mpv can show the video window again while it quits: one more frame
                // lets `place` hide it for good
                if let Some(w) = wake {
                    w();
                }
            });
        }
    }

    /// mpv touches a lot of memory once while starting a video (the GPU driver, decoder setup)
    /// and then only needs a fraction of it: a few seconds after each video starts, and every
    /// few minutes, hand the untouched pages back to Windows (this app's too). Call per frame.
    pub fn trim_memory(&mut self) {
        let (seq, up) = self.snapshot(|s| (s.load_seq, s.load_started.zip(s.startup).map(|(l, d)| l + d)));
        let Some(up) = up else { return };
        let due = match self.trimmed {
            (s, _) if s != seq => up.elapsed() > Duration::from_secs(5),
            (_, Some(at)) => at.elapsed() > Duration::from_secs(300),
            _ => false,
        };
        if !due {
            return;
        }
        self.trimmed = (seq, Some(Instant::now()));
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            if let Some(c) = &self.child {
                K32EmptyWorkingSet(c.as_raw_handle());
            }
            K32EmptyWorkingSet(GetCurrentProcess());
        }
    }

    pub fn toggle_pause(&self) {
        self.command(json!(["cycle", "pause"]));
        let (paused, eof) = self.snapshot(|s| (s.paused, s.eof));
        if !eof {
            self.bezel(if paused { crate::bezel::Bezel::Play } else { crate::bezel::Bezel::Pause });
        }
    }

    pub fn seek_to(&self, t: f64) {
        if self.rewind_live(t) {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.time = t;
        st.eof = false;
        if st.seeking.is_some_and(|at| at.elapsed() < SEEK_WAIT) {
            // still busy with the last one: go there once it's done
            seek_trace(&format!("seek {t:.2} (queued)"));
            st.seek_next = Some(t);
            return;
        }
        st.seeking = Some(Instant::now());
        st.seek_next = None;
        st.seek_sent = t;
        drop(st);
        seek_trace(&format!("seek {t:.2}"));
        self.command(json!(["seek", t, "absolute+exact"]));
    }

    pub fn seek_by(&self, dt: f64) {
        // quick repeats the same way add up in the hint ("20 seconds")
        let (sum, at) = self.seek_sum.get();
        let sum = if at.is_some_and(|a| a.elapsed() < Duration::from_millis(900)) && sum.signum() == dt.signum() { sum + dt } else { dt };
        self.seek_sum.set((sum, Some(Instant::now())));
        self.bezel(crate::bezel::Bezel::Seek(sum));
        let t = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // at the live edge, "back 10 s" is 10 s before the end of what can be rewound
            match (st.live && !st.from_start).then(|| crate::streams::live_dvr(&st.video_id)).flatten() {
                Some(dvr) => (dvr + dt).clamp(0.0, dvr),
                None => (st.time + dt).clamp(0.0, (st.duration - 0.5).max(0.0)),
            }
        };
        self.seek_to(t);
    }

    /// A live stream at its live edge can't seek: seeking back reopens it as a recording from
    /// its beginning (see `streams::live_from_start`) at `t` seconds into that. True when the
    /// seek was handled here (or can't be done yet).
    fn rewind_live(&self, t: f64) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.live || st.from_start || st.video_id.is_empty() {
            return false;
        }
        let Some(dvr) = crate::streams::live_dvr(&st.video_id) else {
            drop(st);
            self.osd("Rewind is getting ready…");
            return true;
        };
        let (Some(mut pref), Some(wake)) = (st.pref.clone(), self.wake.clone()) else { return false };
        if t >= dvr - 8.0 {
            return true; // that's live: already there
        }
        pref.live_from_start = true;
        st.pref = Some(pref.clone());
        st.load_seq += 1;
        st.loading = true;
        let (seq, id, format, paused) = (st.load_seq, st.video_id.clone(), st.ytdl_format.clone(), st.paused);
        drop(st);
        open_streams(self.state.clone(), self.cmd.clone(), wake, seq, id, pref, format, t.max(0.0), paused);
        true
    }

    /// Positions the video window (physical pixels, relative to our client area), or hides it.
    /// `holes` (window-local rects x0,y0,x1,y1) are cut out of it, so our popups, menus and
    /// tooltips that overlap the video stay visible.
    pub fn place(&mut self, r: Option<[i32; 4]>, holes: Vec<[i32; 4]>) {
        let key = r.map(|r| (r, holes.clone()));
        if key == self.placed {
            // hidden, but something (mpv, while it quits) showed it again: a black box
            if key.is_none() && unsafe { IsWindowVisible(self.host) } != 0 {
                crate::backend::SHOW_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
                unsafe { ShowWindow(self.host, SW_HIDE) };
            }
            return;
        }
        // what was under it shows again
        crate::backend::SHOW_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn};
            match r {
                Some([x, y, w, h]) => {
                    let old_size = self.placed.as_ref().map(|(o, _)| (o[2], o[3]));
                    SetWindowPos(self.host, HWND_TOP, x, y, w.max(1), h.max(1), SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    let old_holes = self.placed.as_ref().map(|(_, hh)| hh.clone()).unwrap_or_default();
                    if holes.is_empty() {
                        if std::mem::take(&mut self.cut) {
                            SetWindowRgn(self.host, std::ptr::null_mut(), 1);
                        }
                    } else if holes != old_holes || old_size != Some((w, h)) {
                        let rgn = CreateRectRgn(0, 0, w, h);
                        for [x0, y0, x1, y1] in &holes {
                            let hr = CreateRectRgn(*x0, *y0, *x1, *y1);
                            CombineRgn(rgn, rgn, hr, RGN_DIFF);
                            DeleteObject(hr);
                        }
                        // the window owns the region from here on
                        SetWindowRgn(self.host, rgn, 1);
                        self.cut = true;
                    }
                }
                None => {
                    ShowWindow(self.host, SW_HIDE);
                }
            }
        }
        self.placed = key;
    }

    /// The video window (moved into the pop-out player and back).
    pub fn host(&self) -> isize {
        self.host as isize
    }

    /// Forgets where the video window was placed, so the next `place` moves it.
    pub fn replace_next(&mut self) {
        self.placed = None;
    }

    pub fn snapshot<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if self.started {
            let _ = self.cmd.send(json!(["quit"]));
            std::thread::sleep(Duration::from_millis(150));
        }
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
        }
        // the copy of your cookies given to mpv (and its yt-dlp)
        let _ = std::fs::remove_file(crate::store::cache_dir().join("cookies-mpv.txt"));
        // the pictures shown over the video
        for id in 1..=self.overlays.len() {
            for n in 0..8 {
                let _ = std::fs::remove_file(crate::store::cache_dir().join(format!("overlay-{id}-{n}.bgra")));
            }
        }
    }
}

/// Plays the current video through yt-dlp (slow but works for everything).
/// Looks the streams up (in the background) and opens them at `start` seconds, unless
/// another video was opened meanwhile (`seq`). `keep_paused`: a re-open mid-video keeps the
/// pause state instead of starting playback.
#[allow(clippy::too_many_arguments)]
fn open_streams(state: Arc<Mutex<State>>, cmd: Sender<Value>, wake: Wake, seq: u64, id: String, pref: crate::streams::Pref, format: String, start: f64, keep_paused: bool) {
    let start_prop = if start > 1.0 { format!("{start:.1}") } else { "none".into() };
    std::thread::spawn(move || {
        let r = crate::streams::resolve(&id, &pref, &format, start);
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        if st.load_seq != seq {
            return; // another video was opened meanwhile
        }
        st.lookup = st.load_started.map(|s| s.elapsed());
        let send = |c: Value| {
            let _ = cmd.send(c);
        };
        send(json!(["set_property", "start", start_prop]));
        match r {
            Ok(c) => {
                st.fast = true;
                st.from_start = c.from_start;
                st.live = c.from_start || crate::streams::is_live(&id);
                if st.live && !c.from_start && crate::streams::live_dvr(&id).is_none() {
                    // measure how far back it can be rewound, for the seek bar
                    let (id, pref) = (id.clone(), pref.clone());
                    std::thread::spawn(move || crate::streams::probe_dvr(&id, &pref));
                }
                if !c.from_start && st.live {
                    // the live edge: a live feed can't seek, so a saved position (from watching
                    // the recording earlier) would leave it waiting on a black picture forever
                    send(json!(["set_property", "start", "none"]));
                }
                st.all_subs = c.subs.clone();
                st.pending_subs = c.subs;
                send(json!(["set_property", "user-agent", c.user_agent]));
                send(json!(["set_property", "audio-files", c.audio.into_iter().collect::<Vec<_>>()]));
                send(json!(["set_property", "volume-gain", c.gain_db]));
                send(json!(["loadfile", c.main, "replace"]));
            }
            // YouTube's own "no", which mpv's run of yt-dlp would only repeat (slowly)
            Err(e) if youtube_refused(&e) => {
                send(json!(["stop"]));
                st.error = Some(youtube_reason(&e));
                st.loading = false;
            }
            Err(e) => {
                st.resolve_error = e;
                if crate::streams::is_live(&id) {
                    send(json!(["set_property", "start", "none"]));
                }
                load_ytdl(&st, &cmd)
            }
        }
        // (after loadfile: un-paused while still at the end of the previous video, mpv's
        // keep-open can pause again before the new file is loaded, which then stays paused)
        if !keep_paused {
            send(json!(["set_property", "pause", false]));
        }
        drop(st);
        wake();
    });
}

/// Whether yt-dlp's error is YouTube refusing the video (private, removed, not available…)
/// rather than a network failure that another try could get past.
fn youtube_refused(e: &str) -> bool {
    let network = ["Unable to download", "HTTP Error", "urlopen", "timed out", "getaddrinfo", "Connection"].iter().any(|n| e.contains(n));
    !network && ["not available", "unavailable", "Private video", "removed", "terminated", "members", "will begin", "Premieres"].iter().any(|w| e.contains(w))
}

/// yt-dlp's "[youtube] id: This video is private." as YouTube says it.
fn youtube_reason(e: &str) -> String {
    e.strip_prefix("[youtube] ").map_or(e, |r| r.split_once(": ").map_or(r, |(_, why)| why)).trim().to_string()
}

fn load_ytdl(st: &State, cmd: &Sender<Value>) {
    // yt-dlp doesn't say how loud it is
    let _ = cmd.send(json!(["set_property", "volume-gain", 0.0]));
    let _ = cmd.send(json!(["set_property", "user-agent", crate::yt::UA]));
    let _ = cmd.send(json!(["set_property", "audio-files", Vec::<String>::new()]));
    let _ = cmd.send(json!(["set_property", "ytdl-format", st.ytdl_format]));
    let _ = cmd.send(json!(["loadfile", crate::yt::watch_url(&st.video_id), "replace"]));
}

fn writer(pipe: std::fs::File, rx: Receiver<Value>) {
    let mut out = match pipe.try_clone() {
        Ok(f) => f,
        Err(_) => return,
    };
    let mut input = BufReader::new(pipe);
    let mut id = 1u64;
    let mut send = |cmd: Value, input: &mut BufReader<std::fs::File>| -> bool {
        id += 1;
        let line = json!({ "command": cmd, "request_id": id }).to_string() + "\n";
        if out.write_all(line.as_bytes()).is_err() {
            return false;
        }
        // read until our reply (this connection has events disabled)
        let mut buf = String::new();
        loop {
            buf.clear();
            match input.read_line(&mut buf) {
                Ok(0) | Err(_) => return false,
                Ok(_) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&buf) {
                        if v.get("request_id").and_then(Value::as_u64) == Some(id) {
                            return true;
                        }
                    }
                }
            }
        }
    };
    if !send(json!(["disable_event", "all"]), &mut input) {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        if !send(cmd, &mut input) {
            return;
        }
    }
}

const OBSERVE: [&str; 14] = [
    "time-pos",
    "duration",
    "pause",
    "speed",
    "volume",
    "mute",
    "eof-reached",
    "paused-for-cache",
    "demuxer-cache-time",
    "chapter-list",
    "track-list",
    "sid",
    "video-params",
    "loop-file",
];

fn reader(pipe: std::fs::File, state: Arc<Mutex<State>>, cmd: Sender<Value>, wake: Wake) {
    let Ok(mut out) = pipe.try_clone() else { return };
    for (i, p) in OBSERVE.iter().enumerate() {
        let _ = out.write_all((json!({ "command": ["observe_property", i + 1, p] }).to_string() + "\n").as_bytes());
    }
    let level = if std::env::var_os("YT_TRACE").is_some() { "warn" } else { "error" };
    let _ = out.write_all((json!({ "command": ["request_log_messages", level] }).to_string() + "\n").as_bytes());
    let input = BufReader::new(pipe);
    let mut last_tick = -1i64;
    let mut prev_time = -1.0f64;
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let ev = v.get("event").and_then(Value::as_str).unwrap_or("");
        let mut repaint = true;
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        match ev {
            "property-change" => {
                let data = v.get("data").cloned().unwrap_or(Value::Null);
                let f = data.as_f64();
                let b = data.as_bool().unwrap_or(false);
                match v.get("name").and_then(Value::as_str).unwrap_or("") {
                    "time-pos" => {
                        if let Some(t) = f {
                            if (t - prev_time).abs() > 1.0 {
                                seek_trace(&format!("time {prev_time:.2} -> {t:.2}"));
                            }
                            // mid-seek, mpv still reports where it was (or an older target):
                            // keep showing where we're going, so the seek bar doesn't jump back
                            // and a quick second seek adds to the right place
                            let busy = st.seeking.is_some_and(|at| at.elapsed() < SEEK_WAIT);
                            if !busy {
                                st.time = t;
                            }
                            if st.loading && st.file_started && t > 0.0 {
                                started(&mut st);
                            }
                            if !busy {
                                sponsorblock(&mut st, prev_time, t, &cmd);
                            }
                            prev_time = t;
                            // the UI only needs a few frames a second for the clock and seek bar
                            let tick = (t * 2.0) as i64;
                            repaint = tick != last_tick;
                            last_tick = tick;
                        } else {
                            repaint = false;
                        }
                    }
                    "duration" => st.duration = f.unwrap_or(0.0),
                    "pause" => st.paused = b,
                    "speed" => st.speed = f.unwrap_or(1.0),
                    "volume" => st.volume = f.unwrap_or(100.0),
                    "mute" => st.muted = b,
                    "eof-reached" => {
                        if b && !st.eof {
                            st.ended_count += 1;
                        }
                        st.eof = b;
                    }
                    "paused-for-cache" => {
                        seek_trace(&format!("buffering {b} at {:.2}", st.time));
                        st.buffering = b;
                    }
                    "demuxer-cache-time" => {
                        st.cache_end = f.unwrap_or(0.0);
                        repaint = false;
                    }
                    "chapter-list" => {
                        let list: Vec<Chapter> = data
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .map(|c| Chapter {
                                        time: c.get("time").and_then(Value::as_f64).unwrap_or(0.0),
                                        title: c.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                                    })
                                    .collect()
                            })
.unwrap_or_default();
                        st.chapters = if list.is_empty() { st.desc_chapters.clone() } else { list };
                    }
                    "track-list" => {
                        st.has_subs = data.as_array().map(|a| a.iter().any(|t| t.get("type").and_then(Value::as_str) == Some("sub"))).unwrap_or(false);
                        st.sub_files = data
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|t| t.get("type").and_then(Value::as_str) == Some("sub"))
                            .filter_map(|t| Some((t.get("id")?.as_i64()?, t.get("external-filename").and_then(Value::as_str).unwrap_or("").to_string())))
                            .collect();
                    }
                    "sid" => {
                        st.subs_on = data.as_i64().is_some();
                        st.sid = data.as_i64();
                    }
                    "video-params" => {
                        let g = |k: &str| data.get(k).and_then(Value::as_i64).unwrap_or(0);
                        st.size = (g("w"), g("h"));
                    }
                    "loop-file" => st.loops = data.as_str().map(|s| s != "no").unwrap_or(b) || data.as_i64().is_some(),
                    _ => repaint = false,
                }
            }
            "file-loaded" => {
                st.seeking = None;
                st.seek_next = None;
                st.error = None;
                st.skipped.clear();
                prev_time = -1.0;
            }
            "start-file" => st.file_started = true,
            "playback-restart" => {
                seek_trace(&format!("restart at {:.2}", st.time));
                if let Some(t) = st.seek_next.take().filter(|t| (t - st.seek_sent).abs() > 0.05) {
                    st.seek_sent = t;
                    seek_trace(&format!("seek {t:.2} (from queue)"));
                    st.seeking = Some(Instant::now());
                    let _ = cmd.send(json!(["seek", t, "absolute+exact"]));
                } else {
                    st.seeking = None;
                }
                if st.loading && st.file_started {
                    started(&mut st);
                }
                // captions of the direct streams: added once playing (adding tracks while the
                // audio output starts up stalls mpv)
                let subs = std::mem::take(&mut st.pending_subs);
                // (the language you picked for this video, else the usual one)
                let chosen = st.chosen_sub.as_ref().filter(|(id, _, _)| *id == st.video_id).and_then(|(_, l, n)| subs.iter().position(|s| &s.0 == l && &s.1 == n));
                let pick = chosen.or_else(|| pick_sub(&subs));
                for (i, (lang, name, url, _)) in subs.iter().enumerate() {
                    if !wanted_lang(lang) && Some(i) != chosen {
                        continue;
                    }
                    let flag = if st.want_subs && Some(i) == pick { "select" } else { "auto" };
                    let _ = cmd.send(json!(["sub-add", url, flag, name, lang]));
                }
            }
            "end-file" => {
                if v.get("reason").and_then(Value::as_str) == Some("error") && st.fast && !st.video_id.is_empty() {
                    // the direct stream failed: try again through yt-dlp, from where we were
                    st.fast = false;
                    crate::streams::forget(&st.video_id);
                    let t = st.resume_at();
                    let _ = cmd.send(json!(["set_property", "start", if t > 1.0 { format!("{t:.1}") } else { "none".into() }]));
                    load_ytdl(&st, &cmd);
                } else if v.get("reason").and_then(Value::as_str) == Some("error") {
                    let detail = if st.last_log_error.is_empty() {
                        v.get("file_error").and_then(Value::as_str).unwrap_or("unknown error").to_string()
                    } else {
                        st.last_log_error.clone()
                    };
                    let detail = if detail.starts_with("youtube-dl failed") && !st.resolve_error.is_empty() { youtube_reason(&st.resolve_error) } else { detail };
                    st.error = Some(detail);
                    st.loading = false;
                }
            }
            "log-message" => {
                let text = v.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let level = v.get("level").and_then(Value::as_str).unwrap_or("");
                seek_trace(&format!("mpv {level} {}: {text}", v.get("prefix").and_then(Value::as_str).unwrap_or("")));
                if level != "error" && level != "fatal" {
                    continue;
                }
                // the stream server refused part of a direct stream mid-video (mpv would play
                // on with that track ended: frozen picture, or silence): look the streams up
                // again and continue from here, once
                let prefix = v.get("prefix").and_then(Value::as_str).unwrap_or("");
                if prefix == "curl" && text.contains("HTTP error 403") && st.fast && !st.relooked && !st.from_start && !st.video_id.is_empty() {
                    if let Some(pref) = st.pref.clone() {
                        st.relooked = true;
                        crate::streams::forget(&st.video_id);
                        let t = st.resume_at();
                        let (seq, id, format, paused) = (st.load_seq, st.video_id.clone(), st.ytdl_format.clone(), st.paused);
                        open_streams(state.clone(), cmd.clone(), wake.clone(), seq, id, pref, format, t, paused);
                    }
                }
                if !text.is_empty() {
                    st.last_log_error = text.trim_start_matches("ERROR: ").to_string();
                }
                repaint = false;
            }
            _ => repaint = false,
        }
        drop(st);
        if repaint {
            wake();
        }
    }
}

/// Puts playback right when seeking left it broken. After seeking around, the MP4 reader of
/// mpv's FFmpeg can hand over the wrong part of a stream (it knows some later fragments from
/// earlier seeks and skips the ones in between): the picture runs far ahead of the sound, or
/// freezes for good, or playback jumps to an old spot. Seeking again lands in the same bad
/// cache, so the file is opened again at the right time instead (half a second of loading).
/// Also gives up on seeks mpv never reports done (and makes the one asked for meanwhile).
fn watchdog(pipe: std::fs::File, state: Arc<Mutex<State>>, cmd: Sender<Value>) {
    let Ok(mut out) = pipe.try_clone() else { return };
    let mut input = BufReader::new(pipe);
    // a request and its reply (`None`: mpv is gone)
    let mut ask = |c: Value| -> Option<Value> {
        out.write_all((json!({ "command": c, "request_id": 1 }).to_string() + "\n").as_bytes()).ok()?;
        let mut buf = String::new();
        loop {
            buf.clear();
            if input.read_line(&mut buf).ok()? == 0 {
                return None;
            }
            if let Ok(v) = serde_json::from_str::<Value>(&buf) {
                if v.get("request_id").and_then(Value::as_u64) == Some(1) {
                    return Some(v.get("data").cloned().unwrap_or(Value::Null));
                }
            }
        }
    };
    if ask(json!(["disable_event", "all"])).is_none() {
        return;
    }
    let mut last_log = Instant::now();
    // checks in a row that found sound and picture apart; where playback last stood still and
    // since when; when we last put it right
    let mut apart = 0u32;
    let mut still = (f64::NAN, Instant::now());
    let mut fixed: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let Some(a) = ask(json!(["get_property", "avsync"])) else { return };
        let a = a.as_f64();
        let reopen_at = {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = a.filter(|a| a.abs() > 0.1 || last_log.elapsed() > Duration::from_secs(5)) {
                seek_trace(&format!("avsync {a:.3} at {:.2}", st.time));
                last_log = Instant::now();
            }
            if st.seeking.is_some_and(|at| at.elapsed() >= SEEK_WAIT) {
                st.seeking = None;
                if let Some(t) = st.seek_next.take() {
                    seek_trace(&format!("seek {t:.2} (from queue, after waiting)"));
                    st.seeking = Some(Instant::now());
                    st.seek_sent = t;
                    let _ = cmd.send(json!(["seek", t, "absolute+exact"]));
                }
            }
            // (a live stream at its live edge has no seeking to break)
            let playing = !st.paused && !st.buffering && !st.loading && !st.eof && st.seeking.is_none() && !(st.live && !st.from_start);
            apart = if playing && a.is_some_and(|a| a.abs() > 1.0) { apart + 1 } else { 0 };
            if !playing || st.time != still.0 {
                still = (st.time, Instant::now());
            }
            let frozen = still.1.elapsed() > Duration::from_millis(2500);
            ((apart >= 2 || frozen) && fixed.is_none_or(|f| f.elapsed() > Duration::from_secs(8))).then(|| {
                // the stream that ran ahead is the wrong one: go to where the other one is
                let t = (st.time + a.unwrap_or(0.0).min(0.0)).max(0.0);
                seek_trace(&format!("reopen at {t:.2} ({})", if frozen { "frozen".to_string() } else { format!("{:.2} s apart", a.unwrap_or(0.0)) }));
                t
            })
        };
        let Some(t) = reopen_at else { continue };
        fixed = Some(Instant::now());
        apart = 0;
        still = (f64::NAN, Instant::now());
        let Some(path) = ask(json!(["get_property", "path"])) else { return };
        let Some(path) = path.as_str().filter(|p| !p.is_empty()) else { continue };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.time = t;
        // (until it plays again: not frozen meanwhile)
        st.loading = true;
        // the captions were added to the old file: add them again (as they're set now)
        st.pending_subs = st.all_subs.clone();
        st.want_subs = st.subs_on;
        let _ = cmd.send(json!(["set_property", "start", format!("{t:.2}")]));
        let _ = cmd.send(json!(["loadfile", path, "replace"]));
    }
}

/// With YT_TRACE, what seeking did (in the cache folder's seek.log), to find seek bugs.
fn seek_trace(line: &str) {
    use std::sync::OnceLock;
    static START: OnceLock<Option<Instant>> = OnceLock::new();
    let Some(start) = START.get_or_init(|| std::env::var_os("YT_TRACE").map(|_| Instant::now())) else { return };
    let path = crate::store::cache_dir().join("seek.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{:8.3} {line}", start.elapsed().as_secs_f64());
    }
}

/// The first frame is up: note how long it took.
fn started(st: &mut State) {
    st.loading = false;
    st.opened_at = None;
    st.startup = st.load_started.map(|s| s.elapsed());
    if std::env::var_os("YT_TRACE").is_some() {
        let line = format!("{} {} {:?} (lookup {:?})
", st.video_id, if st.fast { "direct" } else { "yt-dlp" }, st.startup.unwrap_or_default(), st.lookup.unwrap_or_default());
        let path = crate::store::cache_dir().join("startup.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

fn wanted_lang(lang: &str) -> bool {
    let l = lang.split('-').next().unwrap_or("");
    matches!(l, "en" | "he" | "iw")
}

/// The caption track to turn on: English made by people, else Hebrew, else auto-generated.
pub fn pick_sub(subs: &[(String, String, String, bool)]) -> Option<usize> {
    let find = |f: &dyn Fn(&str, bool) -> bool| subs.iter().position(|(l, _, _, auto)| f(l, *auto));
    find(&|l, a| l.starts_with("en") && !a).or_else(|| find(&|l, a| (l.starts_with("he") || l.starts_with("iw")) && !a)).or_else(|| find(&|l, _| wanted_lang(l)))
}

/// Where a skip to `end` should really go: segments that overlap (or follow on at once) are
/// skipped along with it, as playback would land in the middle of them.
fn skip_end(segments: &[(Segment, SegAction)], mut end: f64) -> f64 {
    let further = |end: f64| {
        let more = segments.iter().filter(|(s, a)| *a == SegAction::Skip && s.action == "skip" && s.start <= end && s.end > end);
        more.map(|(s, _)| s.end).max_by(f64::total_cmp)
    };
    while let Some(e) = further(end) {
        end = e;
    }
    end
}

/// Skips (or mutes) SponsorBlock segments when playback crosses into them. Seeking into the
/// middle of a segment yourself doesn't skip it.
fn sponsorblock(st: &mut State, prev: f64, t: f64, cmd: &Sender<Value>) {
    // (without segments there may still be a mute of theirs to end)
    if st.segments.is_empty() && !st.sb_muted {
        return;
    }
    let mut in_mute = false;
    let mut skip_to = None;
    // watching one after all ("Unskip"): the ones it overlaps don't skip either, up to here
    let watching = st.segments.iter().enumerate().filter(|(i, (s, _))| st.skipped.contains(i) && t >= s.start - 0.5 && t < s.end);
    let watch_to = watching.map(|(_, (s, _))| skip_end(&st.segments, s.end)).fold(f64::NEG_INFINITY, f64::max);
    for (i, (seg, action)) in st.segments.iter().enumerate() {
        if *action != SegAction::Skip {
            continue;
        }
        if t < seg.start - 0.5 {
            // rewound before it: it may skip again
            if seg.start > watch_to {
                st.skipped.retain(|&s| s != i);
            }
            continue;
        }
        let inside = t >= seg.start && t < seg.end - 0.25;
        // played into it (time-pos moves a frame at a time), not a jump there
        let played_in = prev < seg.start + 1.0 && (0.0..1.5).contains(&(t - prev));
        match seg.action.as_str() {
            "skip" if inside && !st.skipped.contains(&i) && played_in => {
                skip_to = Some(seg.clone());
            }
            "mute" if t >= seg.start && t < seg.end => in_mute = true,
            _ => {}
        }
    }
    if let Some(mut seg) = skip_to {
        seg.end = skip_end(&st.segments, seg.end);
        let along = st.segments.iter().enumerate().filter(|(_, (s, a))| *a == SegAction::Skip && s.action == "skip" && s.end > t && s.start <= seg.end);
        st.skipped.extend(along.map(|(i, _)| i));
        seek_trace(&format!("sponsorblock skip {prev:.2}/{t:.2} -> {:.2}", seg.end));
        st.seeking = Some(Instant::now());
        st.seek_sent = seg.end;
        let _ = cmd.send(json!(["seek", seg.end, "absolute"]));
        let _ = cmd.send(json!(["show-text", format!("Skipped {}", seg.category.short()), 1600]));
        st.last_skip = Some(Skip { seg, at: Instant::now() });
        st.time = st.last_skip.as_ref().unwrap().seg.end;
    }
    if in_mute && !st.muted {
        st.sb_muted = true;
        let _ = cmd.send(json!(["set_property", "mute", true]));
    } else if !in_mute && st.sb_muted {
        st.sb_muted = false;
        let _ = cmd.send(json!(["set_property", "mute", false]));
    }
}

/// The shader behind [`Player::fill`]: shrinks the picture to a few dozen pixels, blurs
/// that, and pads the picture out to the screen's aspect ratio `a` with it (zoomed to cover,
/// dimmed toward the screen's edges). The picture itself keeps its pixels as they are.
fn fill_shader(a: f64) -> String {
    let wide = format!("MAIN.w MAIN.h {a} * >");
    let shader = r#"//!HOOK MAIN
//!BIND HOOKED
//!SAVE YTFILL_A
//!WIDTH 64
//!HEIGHT 64 MAIN.h * MAIN.w /
//!DESC youtube-rs fill: shrink
vec4 hook() {
    vec2 step = vec2(1.0 / 64.0) * vec2(1.0, HOOKED_size.x / HOOKED_size.y) / 6.0;
    vec4 c = vec4(0.0);
    for (int y = 0; y < 6; y++)
        for (int x = 0; x < 6; x++)
            c += HOOKED_tex(HOOKED_pos + (vec2(float(x), float(y)) - 2.5) * step);
    return c / 36.0;
}

//!HOOK MAIN
//!BIND YTFILL_A
//!SAVE YTFILL_B
//!WIDTH YTFILL_A.w
//!HEIGHT YTFILL_A.h
//!DESC youtube-rs fill: blur across
vec4 hook() {
    vec4 c = vec4(0.0);
    float t = 0.0;
    for (int i = -10; i <= 10; i++) {
        float w = exp(-float(i * i) / 40.0);
        c += w * YTFILL_A_tex(YTFILL_A_pos + vec2(float(i), 0.0) * YTFILL_A_pt);
        t += w;
    }
    return c / t;
}

//!HOOK MAIN
//!BIND YTFILL_B
//!SAVE YTFILL_C
//!WIDTH YTFILL_B.w
//!HEIGHT YTFILL_B.h
//!DESC youtube-rs fill: blur down
vec4 hook() {
    vec4 c = vec4(0.0);
    float t = 0.0;
    for (int i = -10; i <= 10; i++) {
        float w = exp(-float(i * i) / 40.0);
        c += w * YTFILL_B_tex(YTFILL_B_pos + vec2(0.0, float(i)) * YTFILL_B_pt);
        t += w;
    }
    return c / t;
}

//!HOOK MAIN
//!BIND HOOKED
//!BIND YTFILL_C
//!WIDTH MAIN.w @WIDE * MAIN.h @A * 1 @WIDE - * +
//!HEIGHT MAIN.w @A / @WIDE * MAIN.h 1 @WIDE - * +
//!DESC youtube-rs fill: pad
vec4 hook() {
    float v = HOOKED_size.x / HOOKED_size.y;
    float a = @A;
    // the picture's share of the padded frame, and the blurred copy's (zoomed to cover it)
    vec2 f = v > a ? vec2(1.0, a / v) : vec2(v / a, 1.0);
    vec2 cover = v > a ? vec2(a / v, 1.0) : vec2(1.0, v / a);
    vec2 q = (HOOKED_pos - 0.5) / f + 0.5;
    if (q.x >= 0.0 && q.x <= 1.0 && q.y >= 0.0 && q.y <= 1.0)
        return HOOKED_tex((floor(q * HOOKED_size) + 0.5) * HOOKED_pt);
    vec3 c = YTFILL_C_tex((HOOKED_pos - 0.5) * cover + 0.5).rgb;
    // brightest against the picture, darker toward the screen's edges
    vec2 out_ = max(abs(q - 0.5) - 0.5, 0.0) * f;
    float far = max(out_.x / max(0.5 - f.x * 0.5, 0.001), out_.y / max(0.5 - f.y * 0.5, 0.001));
    return vec4(c * mix(0.62, 0.3, clamp(far, 0.0, 1.0)), 1.0);
}
"#;
    shader.replace("@WIDE", &wide).replace("@A", &format!("{a}"))
}

#[cfg(test)]
mod skip_tests {
    use super::*;

    fn state(segs: &[(f64, f64, SegAction)]) -> State {
        let seg = |&(start, end, a)| (Segment { start, end, category: crate::ext::Category::Sponsor, action: "skip".into() }, a);
        State { segments: segs.iter().map(seg).collect(), ..Default::default() }
    }

    /// Plays from `t` to `to` a frame at a time, following skips. The skips made (from, to).
    fn play(st: &mut State, mut t: f64, to: f64) -> Vec<(f64, f64)> {
        let (tx, rx) = channel();
        let mut skips = vec![];
        while t < to {
            let next = t + 0.04;
            sponsorblock(st, t, next, &tx);
            t = next;
            for c in rx.try_iter().filter(|c: &Value| c[0] == "seek") {
                let end = c[1].as_f64().unwrap();
                skips.push((next.round(), end));
                t = end;
            }
        }
        skips
    }

    use SegAction::{Show, Skip as Auto};

    #[test]
    fn overlapping_segments_are_skipped_whole() {
        assert_eq!(play(&mut state(&[(10.0, 20.0, Auto), (15.0, 30.0, Auto)]), 5.0, 40.0), [(10.0, 30.0)]);
        // a chain, in any order, one inside another, and two with the same start
        assert_eq!(play(&mut state(&[(28.0, 35.0, Auto), (15.0, 30.0, Auto), (10.0, 20.0, Auto), (12.0, 14.0, Auto)]), 5.0, 40.0), [(10.0, 35.0)]);
        assert_eq!(play(&mut state(&[(10.0, 30.0, Auto), (10.0, 20.0, Auto)]), 5.0, 40.0), [(10.0, 30.0)]);
    }

    #[test]
    fn other_segments_arent_skipped_along() {
        assert_eq!(play(&mut state(&[(10.0, 20.0, Auto), (25.0, 30.0, Auto)]), 5.0, 40.0), [(10.0, 20.0), (25.0, 30.0)]);
        assert_eq!(play(&mut state(&[(10.0, 20.0, Auto), (15.0, 30.0, Show)]), 5.0, 40.0), [(10.0, 20.0)]);
    }

    #[test]
    fn unskip_plays_all_of_it_until_you_rewind() {
        let mut st = state(&[(10.0, 20.0, Auto), (15.0, 30.0, Auto), (35.0, 38.0, Auto)]);
        assert_eq!(play(&mut st, 5.0, 31.0), [(10.0, 30.0)]);
        assert_eq!(play(&mut st, 10.0, 40.0), [(35.0, 38.0)]);
        assert_eq!(play(&mut st, 5.0, 31.0), [(10.0, 30.0)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A player whose commands arrive here instead of at mpv, muted by a segment of video "a".
    fn muted_by_segment() -> (std::mem::ManuallyDrop<Player>, Receiver<Value>) {
        let (tx, rx) = channel();
        // (not dropped: that would delete the files of an app that's running)
        let mut p = std::mem::ManuallyDrop::new(Player::new(0));
        (p.started, p.cmd) = (true, tx.clone());
        let seg = Segment { start: 1.0, end: 9.0, category: crate::ext::Category::Sponsor, action: "mute".into() };
        {
            let mut st = p.state.lock().unwrap();
            st.video_id = "a".into();
            st.segments = vec![(seg, SegAction::Skip)];
            sponsorblock(&mut st, 1.0, 1.04, &tx);
            st.muted = true; // (mpv says so)
            assert!(st.sb_muted);
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [json!(["set_property", "mute", true])]);
        (p, rx)
    }

    fn load_next(p: &mut Player) {
        let opts = Options { captions: false, volume: 80.0, speed: 1.0, hwdec: false, screenshot_dir: ".".into() };
        let pref = crate::store::Settings::default().stream_pref();
        p.load("b", Some(std::path::Path::new("b.mp4")), 0.0, "", pref, &opts, vec![], Arc::new(|| {})).unwrap();
    }

    #[test]
    fn a_segments_mute_ends_with_its_video() {
        let (mut p, rx) = muted_by_segment();
        load_next(&mut p);
        assert!(rx.try_iter().any(|c| c == json!(["set_property", "mute", false])));
        assert!(!p.snapshot(|s| s.muted || s.sb_muted));
    }

    #[test]
    fn your_own_mute_stays() {
        let (mut p, rx) = muted_by_segment();
        p.state.lock().unwrap().sb_muted = false;
        load_next(&mut p);
        assert!(!rx.try_iter().any(|c| c[1] == "mute"));
        assert!(p.snapshot(|s| s.muted));
    }

    #[test]
    fn a_segments_mute_ends_when_the_segments_go() {
        let (p, rx) = muted_by_segment();
        p.set_segments(vec![]);
        sponsorblock(&mut p.state.lock().unwrap(), 2.0, 2.04, &p.cmd);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [json!(["set_property", "mute", false])]);
    }

    #[test]
    fn youtube_reason_drops_the_yt_dlp_prefix() {
        assert_eq!(super::youtube_reason("[youtube] jfKfPfyJRdk: This live stream recording is not available."), "This live stream recording is not available.");
        assert_eq!(super::youtube_reason("Video unavailable"), "Video unavailable");
    }

    #[test]
    fn only_youtubes_own_refusals_skip_the_second_try() {
        assert!(super::youtube_refused("[youtube] jfKfPfyJRdk: This live stream recording is not available."));
        assert!(super::youtube_refused("[youtube] abc: Private video. Sign in if you've been granted access to this video"));
        assert!(super::youtube_refused("[youtube] abc: Video unavailable. This video has been removed by the uploader"));
        assert!(!super::youtube_refused("[youtube] abc: Unable to download API page: HTTP Error 503: Service Unavailable"));
        assert!(!super::youtube_refused("[youtube] abc: Sign in to confirm you're not a bot"));
        assert!(!super::youtube_refused("no yt-dlp"));
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    /// A player that opened a video at 5:00. Its commands arrive here instead of at mpv.
    fn opened_at_5_min() -> (std::mem::ManuallyDrop<Player>, Receiver<Value>) {
        let (tx, rx) = channel();
        // (not dropped: that would delete the files of an app that's running)
        let mut p = std::mem::ManuallyDrop::new(Player::new(0));
        (p.started, p.cmd) = (true, tx);
        let opts = Options { captions: false, volume: 80.0, speed: 1.0, hwdec: false, screenshot_dir: ".".into() };
        let pref = crate::store::Settings::default().stream_pref();
        p.load("a", Some(std::path::Path::new("a.mp4")), 300.0, "", pref, &opts, vec![], Arc::new(|| {})).unwrap();
        rx.try_iter().count();
        (p, rx)
    }

    /// Has `reader` read these events from mpv.
    fn mpv_says(p: &Player, name: &str, events: &[Value]) {
        let path = std::env::temp_dir().join(format!("youtube-rs-test-{name}-{}", std::process::id()));
        // (what it asks of mpv is written over the empty lines in front)
        let text = "\n".repeat(8000) + &events.iter().map(|e| e.to_string() + "\n").collect::<String>();
        std::fs::write(&path, text).unwrap();
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        reader(f, p.state.clone(), p.cmd.clone(), Arc::new(|| {}));
        let _ = std::fs::remove_file(&path);
    }

    fn time(t: f64) -> Value {
        json!({ "event": "property-change", "name": "time-pos", "data": t })
    }

    #[test]
    fn a_loading_video_keeps_its_place() {
        let (p, _rx) = opened_at_5_min();
        assert_eq!(p.snapshot(|s| (s.loading, s.resume_at())), (true, 300.0));
        // the video before may still say where it was
        mpv_says(&p, "late", &[time(42.0)]);
        assert_eq!(p.snapshot(|s| (s.loading, s.resume_at())), (true, 300.0));
        // once it plays, it's where it plays
        mpv_says(&p, "plays", &[json!({ "event": "start-file" }), time(300.0), time(301.0)]);
        assert_eq!(p.snapshot(|s| (s.loading, s.resume_at())), (false, 301.0));
    }

    #[test]
    fn a_failed_video_keeps_its_place() {
        let (p, rx) = opened_at_5_min();
        p.state.lock().unwrap().fast = true;
        let failed = json!({ "event": "end-file", "reason": "error", "file_error": "loading failed" });
        // the direct stream fails: yt-dlp's goes on from there
        mpv_says(&p, "direct", &[json!({ "event": "start-file" }), failed.clone()]);
        assert!(rx.try_iter().any(|c| c == json!(["set_property", "start", "300.0"])));
        // that fails too: so does Retry
        mpv_says(&p, "yt-dlp", &[json!({ "event": "start-file" }), failed]);
        assert_eq!(p.snapshot(|s| (s.error.is_some(), s.resume_at())), (true, 300.0));
    }
}
