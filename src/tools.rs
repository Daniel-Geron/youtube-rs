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

/// One of the folders Windows keeps for the user. They may have moved it to another disk, so it
/// isn't always the one with that name in their user folder.
fn known_folder(id: &windows_sys::core::GUID, name: &str) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::SHGetKnownFolderPath};
    // (tests stay out of the real ones)
    if !cfg!(test) {
        let mut p: *mut u16 = std::ptr::null_mut();
        // SAFETY: on success it's a text that ends in a zero and is ours to free
        let found = unsafe {
            let ok = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p) >= 0 && !p.is_null();
            let path = ok.then(|| {
                let n = (0..).take_while(|&i| *p.add(i) != 0).count();
                PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n)))
            });
            CoTaskMemFree(p as *const _);
            path
        };
        if let Some(d) = found.filter(|d| d.is_absolute()) {
            return d;
        }
    }
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join(name)
}

pub fn downloads_dir() -> PathBuf {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads, "Downloads")
}

pub fn pictures_dir() -> PathBuf {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Pictures, "Pictures")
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

/// How far a whole download is (0–100) from how far its current stream is: an MP4 comes as a
/// video stream, then an audio one about a tenth its size, so the bar doesn't go back to 0
/// for the audio.
fn overall(fmt: Format, pct: f32, vcodec: &str, acodec: &str) -> f32 {
    match fmt {
        Format::Mp4 if acodec == "none" => pct * 0.9,
        Format::Mp4 if vcodec == "none" => 90.0 + pct * 0.1,
        _ => pct,
    }
}

/// A file yt-dlp leaves behind when it's stopped halfway: "Title [id].f137.mp4.part"…, never
/// a finished "Title [id].mp4".
fn is_leftover(name: &str, id: &str) -> bool {
    let Some((_, rest)) = name.rsplit_once(&format!("[{id}].")) else { return false };
    let stream = rest.strip_prefix('f').and_then(|r| r.split_once('.')).is_some_and(|(n, _)| n.starts_with(|c: char| c.is_ascii_digit()));
    stream || rest.ends_with(".part") || rest.ends_with(".ytdl") || rest.contains(".part-Frag") || rest.starts_with("temp.")
}

/// What a stopped download leaves: yt-dlp's part files, and for an MP3 stopped while
/// converting, the audio it was converting and the half-written MP3 (only ones written since
/// `since`: an earlier finished download of the same video stays).
/// yt-dlp's last error, as a person would say it.
fn download_error(msg: &str, dir: &Path) -> String {
    let msg = msg.trim().trim_start_matches("ERROR: ");
    // "[youtube] <id>: Private video" → "Private video"
    let msg = msg.strip_prefix("[youtube] ").map_or(msg, |r| r.split_once(": ").map_or(r, |(_, why)| why));
    if msg.starts_with("Unable to create directory") || ["[Errno 13]", "[WinError 5]", "[Errno 28]", "No space left"].iter().any(|e| msg.contains(e)) {
        // "Unable to create directory: [WinError 3] The system cannot find the path specified: 'Z:\\'"
        let why = msg.split_once("] ").map_or(msg, |(_, w)| w);
        let why = why.split(": '").next().unwrap_or(why).trim_end_matches('.');
        return format!("Couldn't save to {}: {why}.", dir.display());
    }
    msg.to_string()
}

fn remove_leftovers(dir: &Path, id: &str, fmt: Format, since: std::time::SystemTime) {
    let tag = format!("[{id}].");
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
        let converting = fmt == Format::Mp3
            && name.rsplit_once(&tag).is_some_and(|(_, ext)| matches!(ext, "mp3" | "webm" | "m4a" | "opus" | "ogg"))
            && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t >= since);
        if is_leftover(&name, id) || converting {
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
        let since = std::time::SystemTime::now();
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
            // (which stream: an MP4 comes as video, then audio; and the steps after, which
            // --print's quiet mode doesn't otherwise show)
            "--progress-template",
            "download:PROGRESS %(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s|%(info.vcodec)s|%(info.acodec)s",
            "--progress-template",
            "postprocess:POSTPROCESS %(progress.postprocessor)s",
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
            let mut converting = false;
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                let line = line.trim();
                if let Some(p) = line.strip_prefix("PROGRESS") {
                    let parts: Vec<&str> = p.split('|').map(str::trim).collect();
                    let pct = parts.first().unwrap_or(&"").trim_end_matches('%').trim().parse::<f32>().unwrap_or(0.0);
                    let pct = overall(fmt, pct, parts.get(3).copied().unwrap_or(""), parts.get(4).copied().unwrap_or(""));
                    if (pct - last_pct).abs() >= 0.5 {
                        last_pct = pct;
                        let known = |s: Option<&&str>| s.filter(|s| !s.is_empty() && !s.contains("Unknown") && !s.contains("NA")).map(|s| s.to_string());
                        let (speed, eta) = (known(parts.get(1)).map(|s| s.replace("iB/s", "B/s").replace("MB", " MB").replace("KB", " KB").replace("GB", " GB")), known(parts.get(2)).map(|t| format!("{} left", t.strip_prefix("00:").map(|s| format!("0:{s}")).unwrap_or(t))));
                        send(DlEvent::Progress(job, pct / 100.0, [speed, eta].into_iter().flatten().collect::<Vec<_>>().join(" • ")));
                    }
                    // all of it here: ffmpeg joins the streams or makes the MP3 next (yt-dlp
                    // doesn't report turning audio into an MP3)
                    if pct >= 100.0 && !converting {
                        converting = true;
                        send(DlEvent::Converting(job));
                    }
                } else if !converting && (line.strip_prefix("POSTPROCESS ").is_some_and(|pp| matches!(pp.trim(), "Merger" | "ExtractAudio" | "Metadata")) || line.starts_with("[ExtractAudio]") || line.starts_with("[Merger]")) {
                    converting = true;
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
            remove_leftovers(&dir, &id, fmt, since);
            return;
        }
        match (status, file) {
            (Ok(s), Some(f)) if s.success() => send(DlEvent::Done(job, f)),
            _ => {
                let msg = errors.last().cloned().unwrap_or_else(|| "yt-dlp failed".into());
                send(DlEvent::Failed(job, download_error(&msg, &dir)))
            }
        }
    });
}

/// Opens Explorer with the file selected.
pub fn show_in_folder(path: &Path) {
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    // (quoted by hand: Explorer wants the quotes after the comma)
    let _ = Command::new(windows.join("explorer.exe")).raw_arg(format!("/select,\"{}\"", path.display())).spawn();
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
    fn download_errors_read_plainly() {
        use super::download_error;
        let dir = std::path::Path::new("Z:/nope");
        assert_eq!(download_error("ERROR: Unable to create directory: [WinError 3] The system cannot find the path specified: 'Z:\\\\'", dir), "Couldn't save to Z:/nope: The system cannot find the path specified.");
        assert_eq!(download_error("ERROR: [youtube] jfKfPfyJRdk: This live stream recording is not available.", dir), "This live stream recording is not available.");
        assert_eq!(download_error("yt-dlp failed", dir), "yt-dlp failed");
    }

    #[test]
    fn download_progress_spans_both_streams() {
        use super::{overall, Format};
        assert_eq!(overall(Format::Mp4, 50.0, "avc1.640028", "none"), 45.0);
        assert_eq!(overall(Format::Mp4, 100.0, "avc1.640028", "none"), 90.0);
        assert_eq!(overall(Format::Mp4, 50.0, "none", "mp4a.40.2"), 95.0);
        // one file with both, and audio for an MP3: as it comes
        assert_eq!(overall(Format::Mp4, 50.0, "avc1.42001E", "mp4a.40.2"), 50.0);
        assert_eq!(overall(Format::Mp3, 50.0, "none", "opus"), 50.0);
    }

    #[test]
    fn stopped_mp3_cleans_up_only_its_own_files() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join(format!("youtube-rs-leftovers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("T [abc].mp3");
        std::fs::write(&old, b"finished last week").unwrap();
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        for n in ["T [abc].webm", "T [abc].f251.webm.part", "T [abc].mp4", "U [xyz].webm"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        super::remove_leftovers(&dir, "abc", super::Format::Mp3, since);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, ["T [abc].mp3", "T [abc].mp4", "U [xyz].webm"]);
    }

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
