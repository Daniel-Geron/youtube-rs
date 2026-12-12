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
    pub error: Option<String>,
    /// how long the stream lookup took (for YT_TRACE's startup.log)
    lookup: Option<Duration>,
    pub last_log_error: String,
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
    pub want_subs: bool,
    /// chapters from the description, when the stream has none
    pub desc_chapters: Vec<Chapter>,
    pub load_seq: u64,
    pub load_started: Option<Instant>,
    /// mpv started opening the file of the current `load` (earlier events are the old file's)
    pub file_started: bool,
    /// how long the last video took from `load` to its first frame
    pub startup: Option<Duration>,
}

pub struct Player {
    child: Option<Child>,
    host: HWND,
    cmd: Sender<Value>,
    pub state: Arc<Mutex<State>>,
    placed: Option<([i32; 4], Vec<[i32; 4]>)>,
    pub started: bool,
    wake: Option<Wake>,
    /// (video load the memory was last trimmed for, when)
    trimmed: (u64, Option<Instant>),
    /// the over-the-video animation playing (a newer one cancels it)
    bezel_gen: Arc<std::sync::atomic::AtomicU64>,
    /// seconds seeked by quick repeats, and when last: "20 seconds" after two presses
    seek_sum: std::cell::Cell<(f64, Option<Instant>)>,
    /// the pictures shown over the video (full screen's bars): per overlay, what's shown
    /// (a hash of place + pixels) and how many times its file was written
    overlays: [(Option<u64>, u32); 2],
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
fn kill_with_us(child: &Child) {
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
            overlays: [(None, 0); 2],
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
                state.lock().unwrap().error = Some("mpv didn't start.".into());
                wake();
                return;
            };
            std::thread::spawn(move || writer(control, rx));
            reader(events, state, tx, wake);
        });
        self.started = true;
        self.overlays = [(None, 0); 2];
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

    pub fn osd(&self, text: &str) {
        self.command(json!(["show-text", text, 1400]));
    }

    /// Starts playing a video (from `start` seconds): direct streams when YouTube's iOS API
    /// gives playable ones, else through yt-dlp.
    pub fn load(&mut self, id: &str, start: f64, format: &str, pref: crate::streams::Pref, opts: &Options, segments: Vec<(Segment, SegAction)>, wake: Wake) -> Result<(), String> {
        if !self.started {
            self.start(opts, wake.clone())?;
        }
        let seq = {
            let mut st = self.state.lock().unwrap();
            let keep = (st.speed, st.volume, st.muted, st.subs_on, st.loops, st.load_seq + 1, st.startup);
            *st = State {
                video_id: id.to_string(),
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

    /// Chapters from the description, shown when the stream itself has none.
    pub fn set_desc_chapters(&self, ch: Vec<(f64, String)>) {
        let mut st = self.state.lock().unwrap();
        st.desc_chapters = ch.into_iter().map(|(time, title)| Chapter { time, title }).collect();
        if st.chapters.is_empty() {
            st.chapters = st.desc_chapters.clone();
        }
    }

    pub fn set_segments(&self, segs: Vec<(Segment, SegAction)>) {
        let mut st = self.state.lock().unwrap();
        st.segments = segs;
        st.skipped.clear();
    }

    pub fn stop(&mut self) {
        if self.started {
            self.command(json!(["stop"]));
        }
        let mut st = self.state.lock().unwrap();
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
        {
            let mut st = self.state.lock().unwrap();
            st.time = t;
            st.eof = false;
        }
        self.command(json!(["seek", t, "absolute+exact"]));
    }

    pub fn seek_by(&self, dt: f64) {
        // quick repeats the same way add up in the hint ("20 seconds")
        let (sum, at) = self.seek_sum.get();
        let sum = if at.is_some_and(|a| a.elapsed() < Duration::from_millis(900)) && sum.signum() == dt.signum() { sum + dt } else { dt };
        self.seek_sum.set((sum, Some(Instant::now())));
        self.bezel(crate::bezel::Bezel::Seek(sum));
        let t = {
            let st = self.state.lock().unwrap();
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
        let mut st = self.state.lock().unwrap();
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
                unsafe { ShowWindow(self.host, SW_HIDE) };
            }
            return;
        }
        unsafe {
            use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn};
            match r {
                Some([x, y, w, h]) => {
                    let old_size = self.placed.as_ref().map(|(o, _)| (o[2], o[3]));
                    SetWindowPos(self.host, HWND_TOP, x, y, w.max(1), h.max(1), SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    let old_holes = self.placed.as_ref().map(|(_, hh)| hh.clone()).unwrap_or_default();
                    if holes.is_empty() {
                        if !old_holes.is_empty() {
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
        f(&self.state.lock().unwrap())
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
        // the full screen bars' pictures
        for id in 1..=2 {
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
        let mut st = state.lock().unwrap();
        if st.load_seq != seq {
            return; // another video was opened meanwhile
        }
        st.lookup = st.load_started.map(|s| s.elapsed());
        let send = |c: Value| {
            let _ = cmd.send(c);
        };
        send(json!(["set_property", "start", start_prop]));
        if !keep_paused {
            send(json!(["set_property", "pause", false]));
        }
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
                st.pending_subs = c.subs;
                send(json!(["set_property", "user-agent", c.user_agent]));
                send(json!(["set_property", "audio-files", c.audio.into_iter().collect::<Vec<_>>()]));
                send(json!(["set_property", "volume-gain", c.gain_db]));
                send(json!(["loadfile", c.main, "replace"]));
            }
            Err(_) => {
                if crate::streams::is_live(&id) {
                    send(json!(["set_property", "start", "none"]));
                }
                load_ytdl(&st, &cmd)
            }
        }
        drop(st);
        wake();
    });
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
    let _ = out.write_all((json!({ "command": ["request_log_messages", "error"] }).to_string() + "\n").as_bytes());
    let input = BufReader::new(pipe);
    let mut last_tick = -1i64;
    let mut prev_time = -1.0f64;
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let ev = v.get("event").and_then(Value::as_str).unwrap_or("");
        let mut repaint = true;
        let mut st = state.lock().unwrap();
        match ev {
            "property-change" => {
                let data = v.get("data").cloned().unwrap_or(Value::Null);
                let f = data.as_f64();
                let b = data.as_bool().unwrap_or(false);
                match v.get("name").and_then(Value::as_str).unwrap_or("") {
                    "time-pos" => {
                        if let Some(t) = f {
                            st.time = t;
                            if st.loading && st.file_started && t > 0.0 {
                                started(&mut st);
                            }
                            sponsorblock(&mut st, prev_time, t, &cmd);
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
                    "paused-for-cache" => st.buffering = b,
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
                    }
                    "sid" => st.subs_on = data.as_i64().is_some(),
                    "video-params" => {
                        let g = |k: &str| data.get(k).and_then(Value::as_i64).unwrap_or(0);
                        st.size = (g("w"), g("h"));
                    }
                    "loop-file" => st.loops = data.as_str().map(|s| s != "no").unwrap_or(b) || data.as_i64().is_some(),
                    _ => repaint = false,
                }
            }
            "file-loaded" => {
                st.error = None;
                st.skipped.clear();
                prev_time = -1.0;
            }
            "start-file" => st.file_started = true,
            "playback-restart" => {
                if st.loading && st.file_started {
                    started(&mut st);
                }
                // captions of the direct streams: added once playing (adding tracks while the
                // audio output starts up stalls mpv)
                let subs = std::mem::take(&mut st.pending_subs);
                let pick = pick_sub(&subs);
                for (i, (lang, name, url, _)) in subs.iter().enumerate() {
                    if !wanted_lang(lang) {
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
                    let t = st.time;
                    let _ = cmd.send(json!(["set_property", "start", if t > 1.0 { format!("{t:.1}") } else { "none".into() }]));
                    load_ytdl(&st, &cmd);
                } else if v.get("reason").and_then(Value::as_str) == Some("error") {
                    let detail = if st.last_log_error.is_empty() {
                        v.get("file_error").and_then(Value::as_str).unwrap_or("unknown error").to_string()
                    } else {
                        st.last_log_error.clone()
                    };
                    st.error = Some(detail);
                    st.loading = false;
                }
            }
            "log-message" => {
                let text = v.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                // the stream server refused part of a direct stream mid-video (mpv would play
                // on with that track ended: frozen picture, or silence): look the streams up
                // again and continue from here, once
                let prefix = v.get("prefix").and_then(Value::as_str).unwrap_or("");
                if prefix == "curl" && text.contains("HTTP error 403") && st.fast && !st.relooked && !st.from_start && !st.video_id.is_empty() {
                    if let Some(pref) = st.pref.clone() {
                        st.relooked = true;
                        crate::streams::forget(&st.video_id);
                        let t = st.time;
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

/// The first frame is up: note how long it took.
fn started(st: &mut State) {
    st.loading = false;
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
fn pick_sub(subs: &[(String, String, String, bool)]) -> Option<usize> {
    let find = |f: &dyn Fn(&str, bool) -> bool| subs.iter().position(|(l, _, _, auto)| f(l, *auto));
    find(&|l, a| l.starts_with("en") && !a).or_else(|| find(&|l, a| (l.starts_with("he") || l.starts_with("iw")) && !a)).or_else(|| find(&|l, _| wanted_lang(l)))
}

/// Skips (or mutes) SponsorBlock segments when playback crosses into them. Seeking into the
/// middle of a segment yourself doesn't skip it.
fn sponsorblock(st: &mut State, prev: f64, t: f64, cmd: &Sender<Value>) {
    if st.segments.is_empty() {
        return;
    }
    let mut in_mute = false;
    let mut skip_to = None;
    for (i, (seg, action)) in st.segments.iter().enumerate() {
        if *action != SegAction::Skip {
            continue;
        }
        if t < seg.start - 0.5 {
            // rewound before it: it may skip again
            if let Some(p) = st.skipped.iter().position(|&s| s == i) {
                st.skipped.swap_remove(p);
            }
            continue;
        }
        let inside = t >= seg.start && t < seg.end - 0.25;
        match seg.action.as_str() {
            "skip" if inside && !st.skipped.contains(&i) && (prev < seg.start + 1.0) => {
                skip_to = Some((i, seg.clone()));
            }
            "mute" if t >= seg.start && t < seg.end => in_mute = true,
            _ => {}
        }
    }
    if let Some((i, seg)) = skip_to {
        st.skipped.push(i);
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
