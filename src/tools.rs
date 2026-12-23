//! Finding the helper programs (mpv plays the video, yt-dlp reads YouTube's streams,
//! ffmpeg converts downloads, node runs YouTube's player JavaScript for yt-dlp) and the
//! downloader.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

pub const NO_WINDOW: u32 = 0x0800_0000;

fn search(name: &str, extra: &[PathBuf]) -> Option<PathBuf> {
    // next to youtube-rs.exe first (portable setup), then the usual install places, then PATH
    let mut dirs: Vec<PathBuf> = vec![];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
            dirs.push(d.join("bin"));
        }
    }
    dirs.push(crate::store::data_dir().join("bin"));
    dirs.extend(extra.iter().cloned());
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Microsoft").join("WinGet").join("Links"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn mpv() -> Option<&'static Path> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| {
        let pf = |v: &str| std::env::var_os(v).map(PathBuf::from);
        let mut extra = vec![];
        for base in [pf("ProgramFiles"), pf("ProgramFiles(x86)"), pf("LOCALAPPDATA").map(|p| p.join("Programs"))].into_iter().flatten() {
            extra.push(base.join("MPV Player"));
            extra.push(base.join("mpv"));
        }
        if let Some(scoop) = pf("USERPROFILE").map(|p| p.join("scoop").join("apps").join("mpv").join("current")) {
            extra.push(scoop);
        }
        search("mpv.exe", &extra)
    })
    .as_deref()
}

pub fn ytdlp() -> Option<&'static Path> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| search("yt-dlp.exe", &[])).as_deref()
}

pub fn ffmpeg_dir() -> Option<&'static Path> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| search("ffmpeg.exe", &[]).and_then(|p| p.parent().map(Path::to_path_buf))).as_deref()
}

/// node, for YouTube's player challenges (`jsc.rs`).
pub fn node() -> Option<&'static Path> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| search("node.exe", &[PathBuf::from(r"C:\Program Files\nodejs")])).as_deref()
}

/// yt-dlp needs a JavaScript runtime for YouTube; it looks for Deno by default.
pub fn js_runtime() -> Option<&'static str> {
    static P: OnceLock<Option<&'static str>> = OnceLock::new();
    *P.get_or_init(|| {
        if search("deno.exe", &[]).is_some() {
            Some("deno")
        } else if search("node.exe", &[PathBuf::from(r"C:\Program Files\nodejs")]).is_some() {
            Some("node")
        } else {
            None
        }
    })
}

pub fn missing() -> Vec<&'static str> {
    let mut m = vec![];
    if mpv().is_none() {
        m.push("mpv");
    }
    if ytdlp().is_none() {
        m.push("yt-dlp");
    }
    m
}

pub fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads")).unwrap_or_else(|| PathBuf::from("."))
}

// ------------------------------------------------------------------ downloads

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Mp3,
    Mp4,
}

/// Stops a running download.
#[derive(Clone, Default)]
pub struct Cancel {
    pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    asked: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Cancel {
    pub fn cancel(&self) {
        self.asked.store(true, std::sync::atomic::Ordering::SeqCst);
        // (yt-dlp and the ffmpeg it started; the number is cleared before the process is let
        // go of, so it can't be another program's by now)
        if let Some(pid) = *self.pid.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(NO_WINDOW).status();
        }
    }

    fn asked(&self) -> bool {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A file yt-dlp leaves behind when it's stopped halfway: "Title [id].f137.mp4.part"…, never
/// a finished "Title [id].mp4".
fn is_leftover(name: &str, id: &str) -> bool {
    let Some((_, rest)) = name.rsplit_once(&format!("[{id}].")) else { return false };
    let stream = rest.strip_prefix('f').and_then(|r| r.split_once('.')).is_some_and(|(n, _)| n.starts_with(|c: char| c.is_ascii_digit()));
    stream || rest.ends_with(".part") || rest.ends_with(".ytdl") || rest.contains(".part-Frag") || rest.starts_with("temp.")
}

fn remove_leftovers(dir: &Path, id: &str) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_str().is_some_and(|n| is_leftover(n, id)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub enum DlEvent {
    /// done (0..1), and "4.2 MiB/s, 0:12 left"
    Progress(u64, f32, String),
    Converting(u64),
    Done(u64, PathBuf),
    Failed(u64, String),
}

/// Downloads a video with yt-dlp, like the MP3/MP4 button from the browser userscript.
#[allow(clippy::too_many_arguments)]
pub fn download(job: u64, id: String, url: String, fmt: Format, dir: PathBuf, cancel: Cancel, tx: Sender<DlEvent>, wake: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let send = |e: DlEvent| {
            let _ = tx.send(e);
            wake();
        };
        let Some(exe) = ytdlp() else {
            send(DlEvent::Failed(job, "yt-dlp isn't installed (winget install yt-dlp.yt-dlp).".into()));
            return;
        };
        let mut cmd = Command::new(exe);
        if let Some(js) = js_runtime() {
            cmd.args(["--js-runtimes", js]);
        }
        if let Some(ff) = ffmpeg_dir() {
            cmd.arg("--ffmpeg-location").arg(ff);
        }
        match fmt {
            Format::Mp3 => cmd.args(["-x", "--audio-format", "mp3", "--audio-quality", "0"]),
            Format::Mp4 => cmd.args(["-f", "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/bv*+ba/b", "--merge-output-format", "mp4"]),
        };
        cmd.args([
            "--no-playlist",
            "--embed-metadata",
            "--newline",
            "--progress",
            "--color",
            "never",
            "--encoding",
            "utf-8",
            "--progress-template",
            "download:PROGRESS %(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s",
            "--print",
            "after_move:FILE %(filepath)s",
            "-P",
        ]);
        cmd.arg(&dir).args(["-o", "%(title)s [%(id)s].%(ext)s", "--", &url]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()).creation_flags(NO_WINDOW);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return send(DlEvent::Failed(job, e.to_string())),
        };
        *cancel.pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(child.id());
        if cancel.asked() {
            cancel.cancel(); // asked for while it started
        }
        let stderr = child.stderr.take();
        let errs = std::thread::spawn(move || {
            use std::io::BufRead;
            let mut last = vec![];
            if let Some(e) = stderr {
                for line in std::io::BufReader::new(e).lines().map_while(Result::ok) {
                    if line.contains("ERROR") {
                        last.push(line);
                    }
                }
            }
            last
        });
        let mut file = None;
        if let Some(out) = child.stdout.take() {
            use std::io::BufRead;
            let mut last_pct = -1.0;
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                let line = line.trim();
                if let Some(p) = line.strip_prefix("PROGRESS") {
                    let mut parts = p.split('|').map(str::trim);
                    let pct = parts.next().unwrap_or("").trim_end_matches('%').trim().parse::<f32>().unwrap_or(0.0);
                    if (pct - last_pct).abs() >= 0.5 {
                        last_pct = pct;
                        let known = |s: Option<&str>| s.filter(|s| !s.is_empty() && !s.contains("Unknown") && !s.contains("NA")).map(str::to_string);
                        let (speed, eta) = (known(parts.next()).map(|s| s.replace("iB/s", "B/s").replace("MB", " MB").replace("KB", " KB").replace("GB", " GB")), known(parts.next()).map(|t| format!("{} left", t.strip_prefix("00:").map(|s| format!("0:{s}")).unwrap_or(t))));
                        send(DlEvent::Progress(job, pct / 100.0, [speed, eta].into_iter().flatten().collect::<Vec<_>>().join(" • ")));
                    }
                } else if line.starts_with("[ExtractAudio]") || line.starts_with("[Merger]") {
                    send(DlEvent::Converting(job));
                } else if let Some(f) = line.strip_prefix("FILE ") {
                    file = Some(PathBuf::from(f.trim()));
                }
            }
        }
        *cancel.pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let status = child.wait();
        let errors = errs.join().unwrap_or_default();
        if cancel.asked() && file.is_none() {
            remove_leftovers(&dir, &id);
            return;
        }
        match (status, file) {
            (Ok(s), Some(f)) if s.success() => send(DlEvent::Done(job, f)),
            _ => {
                let msg = errors.last().cloned().unwrap_or_else(|| "yt-dlp failed".into());
                send(DlEvent::Failed(job, msg.replace("ERROR: ", "")))
            }
        }
    });
}

/// Opens Explorer with the file selected.
pub fn show_in_folder(path: &Path) {
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let _ = Command::new(windows.join("explorer.exe")).arg(format!("/select,{}", path.display())).spawn();
}

/// Subscriptions of a signed-in browser (yt-dlp reads the browser's YouTube cookies; Chrome,
/// Edge and Brave open a window to sign in).
pub fn subscriptions_from_browser(browser: &str) -> Result<Vec<(String, String)>, String> {
    let exe = ytdlp().ok_or("yt-dlp isn't installed.")?;
    let file = if crate::chromium::is(browser) { Some(crate::auth::window_cookie_file(browser)?) } else { None };
    let mut cmd = Command::new(exe);
    match &file {
        Some(f) => cmd.arg("--cookies").arg(f),
        None => cmd.args(["--cookies-from-browser", browser]),
    };
    cmd.args(["--flat-playlist", "-J", "--encoding", "utf-8"]);
    if let Some(js) = js_runtime() {
        cmd.args(["--js-runtimes", js]);
    }
    cmd.arg("https://www.youtube.com/feed/channels");
    let out = cmd.stdin(Stdio::null()).creation_flags(NO_WINDOW).output();
    if let Some(f) = file {
        let _ = std::fs::remove_file(f);
    }
    let out = out.map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp failed").replace("ERROR: ", "");
        return Err(line);
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let mut subs = vec![];
    for e in v.get("entries").and_then(|e| e.as_array()).into_iter().flatten() {
        let id = e.get("channel_id").or_else(|| e.get("id")).and_then(|x| x.as_str()).unwrap_or("");
        let name = e.get("title").or_else(|| e.get("channel")).and_then(|x| x.as_str()).unwrap_or("");
        if id.starts_with("UC") {
            subs.push((id.to_string(), name.to_string()));
        }
    }
    if subs.is_empty() {
        return Err("No subscriptions found. Make sure you're signed in to YouTube in that browser.".into());
    }
    Ok(subs)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_leftovers_are_removed() {
        let left = |n| super::is_leftover(n, "aqz-KE-bpKQ");
        assert!(left("Big [aqz-KE-bpKQ].f137.mp4.part"));
        assert!(left("Big [aqz-KE-bpKQ].f140.m4a"));
        assert!(left("Big [aqz-KE-bpKQ].webm.ytdl"));
        assert!(left("Big [aqz-KE-bpKQ].temp.mp4"));
        assert!(!left("Big [aqz-KE-bpKQ].mp4"));
        assert!(!left("Big [aqz-KE-bpKQ].flac"));
        assert!(!left("Other [jNQXAC9IVRw].f137.mp4.part"));
        assert!(!left("notes.part"));
    }
}
