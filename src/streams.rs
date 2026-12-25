//! Stream lookup, done by us (not by mpv) so it can be cached and prefetched:
//!
//! 1. YouTube's iOS apps' API: one `/player` call (~0.2 s) with direct stream URLs. The main
//!    iOS app has every format, but its URLs now often refuse to play (403) without a token;
//!    the iOS "YouTube Create" app's URLs play (H.264 up to 1080p). Both are asked at once and
//!    a quick range request checks which URLs the stream server accepts.
//!    (Since late 2026 YouTube answers these with "confirm you're not a bot" on many
//!    connections.)
//! 2. Signed in: YouTube's web API as Safari asks it (~0.3 s), with your cookies. Its HLS
//!    playlists (audio and video together, H.264 up to 1080p) play once the playlist URL's
//!    `n` challenge is solved (`jsc.rs`, ~0.1 s).
//! 3. Otherwise yt-dlp (~4 s, it solves YouTube's JavaScript challenges) picks the streams;
//!    its TV-app links only work after the ad YouTube would have shown first.
//!
//! Results stay valid for hours. The likely next video is looked up while the current one
//! plays (both ways), and hovered thumbnails the quick way, so most videos start instantly.

use crate::store::Codec;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// An iOS app whose `/player` answers carry playable URLs.
struct Client {
    name: &'static str,
    id: &'static str,
    version: &'static str,
    ua: &'static str,
}

const IOS: Client = Client {
    name: "IOS",
    id: "5",
    version: "20.10.4",
    ua: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
};
const IOS_PRODUCER: Client = Client {
    name: "IOS_PRODUCER",
    id: "92",
    version: "0.147.945",
    ua: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
};
const TTL: Duration = Duration::from_secs(3 * 3600);

#[derive(Clone, Debug)]
struct Format {
    url: String,
    video: bool,
    codec: String,
    height: u64,
    fps: u64,
    bitrate: u64,
    drc: bool,
    default_audio: bool,
    /// bytes, 0 when unknown
    len: u64,
}

#[derive(Clone, Debug)]
pub struct Info {
    formats: Vec<Format>,
    hls: Option<String>,
    /// a video's HLS qualities (height, playlist URL or local file), from the web API
    variants: Vec<(u64, String)>,
    live: bool,
    /// the user agent the stream URLs were made for
    ua: &'static str,
    storyboard: Option<Storyboard>,
    /// (language code, name, url, auto-generated)
    pub subs: Vec<(String, String, String, bool)>,
    /// how much louder than YouTube's loudness target the video is, in dB
    loudness: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pref {
    pub max_height: u32,
    pub codec: Codec,
    pub audio_only: bool,
    /// a live stream from its beginning (as far back as YouTube keeps it) instead of live
    pub live_from_start: bool,
    /// turn loud videos down to YouTube's loudness target, as YouTube's own player does
    pub normalize: bool,
}

/// What mpv should open.
#[derive(Clone, Debug)]
pub struct Chosen {
    pub main: String,
    pub audio: Option<String>,
    pub subs: Vec<(String, String, String, bool)>,
    pub user_agent: String,
    /// unix time before which the stream server refuses these URLs (yt-dlp's TV streams)
    pub available_at: f64,
    /// a live stream played from its beginning (a playlist file we wrote)
    pub from_start: bool,
    /// the volume change (dB, never above 0) that brings it to YouTube's loudness target
    pub gain_db: f64,
    /// a live stream's HLS playlist (yt-dlp's answer), for playing it from the start
    pub live_hls: Option<String>,
}

enum Slot {
    Pending,
    Ready(Instant, Result<Info, String>),
}

type Cache = Mutex<HashMap<String, Slot>>;

fn ios_cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(8)))
            .user_agent(IOS.ua)
            .build()
            .into()
    })
}

/// Looks a video up in `cache`, waiting for a lookup already in flight, else runs `fetch`.
fn cached(cache: &Cache, id: &str, wait: Duration, fetch: impl FnOnce() -> Result<Info, String>) -> Result<Info, String> {
    let deadline = Instant::now() + wait;
    loop {
        {
            let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
            match c.get(id) {
                Some(Slot::Ready(at, r)) if at.elapsed() < TTL => return r.clone(),
                Some(Slot::Pending) if Instant::now() < deadline => {}
                _ => {
                    c.insert(id.to_string(), Slot::Pending);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let r = fetch();
    // a failure isn't remembered for long: it may be a network hiccup
    let at = if r.is_ok() { Instant::now() } else { Instant::now() - TTL + Duration::from_secs(60) };
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), Slot::Ready(at, r.clone()));
    r
}

// ------------------------------------------------------------------ 1. iOS API

fn ios_fetch(id: &str) -> Result<Info, String> {
    // the iOS apps (the main app's formats when its URLs play, else the Create app's; captions
    // only come with the main app's answer) and, signed in, the web API, all at once: the
    // first good answer wins. While YouTube refuses the iOS apps ("not a bot"), signed-in
    // lookups skip them for a while.
    enum R {
        Main(Result<(Info, bool), String>),
        Producer(Result<(Info, bool), String>),
        Web(Result<Info, String>),
    }
    static IOS_REFUSED: Mutex<Option<Instant>> = Mutex::new(None);
    let account = crate::auth::current();
    let skip_ios = account.is_some() && IOS_REFUSED.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at.elapsed() < Duration::from_secs(15 * 60));
    let (tx, rx) = std::sync::mpsc::channel();
    let mut expected = 0;
    if !skip_ios {
        for main in [true, false] {
            let (tx, id) = (tx.clone(), id.to_string());
            std::thread::spawn(move || {
                let _ = tx.send(if main { R::Main(ios_player(&id, &IOS)) } else { R::Producer(ios_player(&id, &IOS_PRODUCER)) });
            });
        }
        expected += 2;
    }
    if let Some(a) = account {
        let (tx, id) = (tx.clone(), id.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(R::Web(web_player(&id, &a)));
        });
        expected += 1;
    }
    drop(tx);
    let (mut main, mut producer, mut web) = (None, None, None);
    for _ in 0..expected {
        let Ok(r) = rx.recv() else { break };
        match r {
            R::Main(r) => main = Some(r),
            R::Producer(r) => producer = Some(r),
            R::Web(r) => web = Some(r),
        }
        // (the main app's live streams stop after 30 s without a token)
        if let Some(Ok((m, true))) = &main {
            if !m.live {
                return Ok(m.clone());
            }
        }
        if let Some(Ok(w)) = &web {
            return Ok(w.clone());
        }
        if let (Some(Ok((p, true))), Some(m)) = (&producer, &main) {
            let mut p = p.clone();
            if let Ok((m, _)) = m {
                p.subs = m.subs.clone();
                p.storyboard = p.storyboard.clone().or(m.storyboard.clone());
            }
            return Ok(p);
        }
    }
    if let Some(Ok((m, true))) = main {
        return Ok(m);
    }
    let ios_err = match (&main, &producer) {
        (Some(Err(e)), _) => Some(e.clone()),
        (Some(Ok(_)), _) | (_, Some(Ok(_))) => Some("restricted streams".to_string()),
        _ => None,
    };
    if ios_err.as_deref().is_some_and(|e| e.contains("not a bot") || e.contains("Sign in")) {
        *IOS_REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
    let web_err = web.and_then(|w| w.err());
    log_web(&format!("{id}: iOS: {ios_err:?}; web: {web_err:?}"));
    Err(ios_err.or(web_err).unwrap_or_else(|| "lookup failed".into()))
}

// ------------------------------------------------------------------ 2. web API, signed in

const WEB_VERSION: &str = "2.20260708.00.00";
const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)";

/// The quality a video's HLS playlist is fetched ahead for (the last one asked for).
static WANT_HEIGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1080);

/// With YT_TRACE, why the quick lookups failed (in the cache folder's streams.log).
fn log_web(msg: &str) {
    if std::env::var_os("YT_TRACE").is_some() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::store::cache_dir().join("streams.log")) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// The web API's `/player` answer for a signed-in Safari: HLS playlists, plus captions and
/// seek previews. Also gets the playlist of the quality that will most likely be played, and
/// keeps it as a file, so mpv starts on the first video segment right away.
fn web_player(id: &str, account: &crate::auth::Account) -> Result<Info, String> {
    let t = Instant::now();
    let player = crate::jsc::player()?;
    let body = json!({
        "context": { "client": { "clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "en", "gl": "US", "userAgent": SAFARI_UA } },
        "videoId": id,
        "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS", "signatureTimestamp": player.sts } },
        "contentCheckOk": true, "racyCheckOk": true
    });
    let (cookie, auth) = account.headers();
    let mut req = agent()
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("User-Agent", SAFARI_UA)
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", WEB_VERSION)
        .header("Origin", crate::auth::ORIGIN)
        .header("X-Origin", crate::auth::ORIGIN)
        .header("X-Goog-AuthUser", "0")
        .header("Cookie", cookie)
        .header("Authorization", auth);
    if !account.page_id.is_empty() {
        req = req.header("X-Goog-PageId", &account.page_id);
    }
    let mut r = req.send(body.to_string()).map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let v: Value = serde_json::from_str(&r.body_mut().with_config().limit(8 << 20).read_to_string().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let mut info = parse_ios(&v)?;
    // the web API's other streams need a token we don't have; only HLS plays
    info.formats.clear();
    info.ua = SAFARI_UA;
    let hls = info.hls.take().ok_or("no HLS streams")?;
    let hls = crate::jsc::solve_url(&player, &hls)?;
    if !info.live {
        let get = |u: &str| -> Result<String, String> {
            let mut r = agent().get(u).header("User-Agent", SAFARI_UA).call().map_err(|e| e.to_string())?;
            if r.status() != 200 {
                return Err(format!("HTTP {}", r.status().as_u16()));
            }
            r.body_mut().with_config().limit(8 << 20).read_to_string().map_err(|e| e.to_string())
        };
        info.variants = hls_variants(&get(&hls)?);
        if info.variants.is_empty() {
            return Err("empty HLS playlist".into());
        }
        let want = WANT_HEIGHT.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(i) = pick_variant(&info.variants, want) {
            let pl = get(&info.variants[i].1)?;
            if pl.contains("#EXT-X-ENDLIST") {
                let path = crate::store::cache_dir().join(format!("hls-{id}-{}.m3u8", info.variants[i].0));
                clean_playlists();
                if std::fs::write(&path, pl).is_ok() {
                    info.variants[i].1 = path.to_string_lossy().into_owned();
                }
            }
        }
    }
    info.hls = Some(hls);
    log_web(&format!("{id}: web {:?} (player {})", t.elapsed(), player.id));
    Ok(info)
}

/// The qualities in an HLS master playlist: (height, playlist URL), lowest first.
fn hls_variants(master: &str) -> Vec<(u64, String)> {
    let mut out = vec![];
    let mut lines = master.lines();
    while let Some(l) = lines.next() {
        if let Some(attrs) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            let h = attrs.split("RESOLUTION=").nth(1).and_then(|r| r.split(',').next()).and_then(|r| r.split('x').nth(1)).and_then(|h| h.parse().ok()).unwrap_or(0);
            if let Some(u) = lines.by_ref().find(|u| !u.starts_with('#') && !u.trim().is_empty()) {
                out.push((h, u.trim().to_string()));
            }
        }
    }
    out.sort_by_key(|v| v.0);
    out
}

/// The best quality up to `max` (0: any), else the lowest.
fn pick_variant(v: &[(u64, String)], max: u64) -> Option<usize> {
    let max = if max == 0 { u64::MAX } else { max };
    v.iter().enumerate().filter(|(_, x)| x.0 <= max).max_by_key(|(_, x)| x.0).map(|(i, _)| i).or(if v.is_empty() { None } else { Some(0) })
}

/// Playlists written for earlier videos (their URLs expire after some hours).
fn clean_playlists() {
    for e in std::fs::read_dir(crate::store::cache_dir()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(5 * 3600));
        if old && e.file_name().to_string_lossy().starts_with("hls-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// One app's `/player` answer, and whether the stream server accepts its URLs.
fn ios_player(id: &str, c: &Client) -> Result<(Info, bool), String> {
    let body = json!({
        "context": { "client": {
            "clientName": c.name, "clientVersion": c.version, "deviceMake": "Apple", "deviceModel": "iPhone16,2",
            "osName": "iPhone", "osVersion": "18.3.2.22D82", "hl": "en", "gl": "US"
        }},
        "videoId": id, "contentCheckOk": true, "racyCheckOk": true
    });
    let mut r = agent()
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("User-Agent", c.ua)
        .header("X-YouTube-Client-Name", c.id)
        .header("X-YouTube-Client-Version", c.version)
        .send(body.to_string())
        .map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let v: Value = serde_json::from_str(&r.body_mut().with_config().limit(8 << 20).read_to_string().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let mut info = parse_ios(&v)?;
    info.ua = c.ua;
    // mpv reads streams with open-ended range requests; check the server serves those
    // and that it serves all of a file: some answers' URLs only serve roughly the first half
    // of a video (403 after that), which would freeze the picture mid-video while the sound
    // plays on. The end of the biggest video stream tells.
    let ok = if info.live {
        info.hls.is_some()
    } else {
        let audio = info.formats.iter().find(|f| !f.video);
        let video = info.formats.iter().filter(|f| f.video && f.len > 4096).max_by_key(|f| f.len);
        std::thread::scope(|s| {
            let v = s.spawn(|| video.is_none_or(|f| serves_range(&f.url, c.ua, &format!("bytes={}-{}", f.len - 1024, f.len - 1))));
            audio.is_some_and(|f| serves_range(&f.url, c.ua, "bytes=0-")) && v.join().unwrap_or(false)
        })
    };
    Ok((info, ok))
}

fn parse_ios(v: &Value) -> Result<Info, String> {
    let status = v.pointer("/playabilityStatus/status").and_then(Value::as_str).unwrap_or("");
    if status != "OK" {
        let reason = v.pointer("/playabilityStatus/reason").and_then(Value::as_str).unwrap_or(status);
        return Err(reason.to_string());
    }
    let sd = v.get("streamingData").ok_or("no streams")?;
    let live = v.pointer("/videoDetails/isLive").and_then(Value::as_bool).unwrap_or(false);
    let mut formats = vec![];
    for f in sd.get("adaptiveFormats").and_then(Value::as_array).into_iter().flatten() {
        let Some(url) = f.get("url").and_then(Value::as_str) else { continue };
        let mime = f.get("mimeType").and_then(Value::as_str).unwrap_or("");
        let codec = mime.split("codecs=\"").nth(1).unwrap_or("").trim_end_matches('"').to_string();
        let n = |k: &str| f.get(k).and_then(Value::as_u64).unwrap_or(0);
        let xtags = f.get("xtags").and_then(Value::as_str).unwrap_or("");
        formats.push(Format {
            url: url.to_string(),
            video: mime.starts_with("video/"),
            codec,
            height: n("height"),
            fps: n("fps"),
            bitrate: n("bitrate"),
            drc: f.get("isDrc").and_then(Value::as_bool).unwrap_or(false) || xtags_say_drc(xtags),
            default_audio: f.pointer("/audioTrack/audioIsDefault").and_then(Value::as_bool).unwrap_or(true),
            len: f.get("contentLength").and_then(Value::as_str).and_then(|n| n.parse().ok()).unwrap_or(0),
        });
    }
    let hls = sd.get("hlsManifestUrl").and_then(Value::as_str).map(str::to_string);
    if formats.is_empty() && hls.is_none() {
        return Err("no direct streams".into());
    }
    let mut subs = vec![];
    for t in v.pointer("/captions/playerCaptionsTracklistRenderer/captionTracks").and_then(Value::as_array).into_iter().flatten() {
        let lang = t.get("languageCode").and_then(Value::as_str).unwrap_or("").to_string();
        let base = t.get("baseUrl").and_then(Value::as_str).unwrap_or("");
        if base.is_empty() {
            continue;
        }
        let name = t.get("name").map(crate::yt::text).unwrap_or_else(|| lang.clone());
        let auto = t.get("kind").and_then(Value::as_str) == Some("asr");
        let url = format!("{}&fmt=vtt", base.replace("&fmt=srv3", ""));
        subs.push((lang, name, url, auto));
    }
    let storyboard = v.pointer("/storyboards/playerStoryboardSpecRenderer/spec").and_then(Value::as_str).and_then(Storyboard::parse);
    let loudness = v.pointer("/playerConfig/audioConfig/loudnessDb").and_then(Value::as_f64).filter(|l| l.is_finite());
    Ok(Info { formats, hls, variants: vec![], live, ua: IOS.ua, storyboard, subs, loudness })
}

/// True when the stream server serves `range` of the URL.
fn serves_range(url: &str, ua: &str, range: &str) -> bool {
    match agent().get(url).header("Range", range).header("User-Agent", ua).call() {
        // dropping the response closes the connection without reading the body
        Ok(r) => matches!(r.status().as_u16(), 200 | 206),
        Err(_) => false,
    }
}

// ------------------------------------------------------------------ 2. yt-dlp

type ChosenCache = Mutex<HashMap<String, (Instant, Option<Result<Chosen, String>>)>>;

fn ytdlp_cache() -> &'static ChosenCache {
    static C: OnceLock<ChosenCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Lets yt-dlp pick the streams (`format` is a yt-dlp format selector). Cached per video
/// and format; a lookup already running is waited for.
fn ytdlp(id: &str, format: &str) -> Result<Chosen, String> {
    let key = format!("{id}|{format}");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        {
            let mut c = ytdlp_cache().lock().unwrap_or_else(|e| e.into_inner());
            match c.get(&key) {
                Some((at, Some(r))) if at.elapsed() < TTL => return r.clone(),
                Some((_, None)) if Instant::now() < deadline => {}
                _ => {
                    c.insert(key.clone(), (Instant::now(), None));
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let r = ytdlp_fetch(id, format);
    let at = if r.is_ok() { Instant::now() } else { Instant::now() - TTL + Duration::from_secs(60) };
    ytdlp_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, (at, Some(r.clone())));
    r
}

fn ytdlp_fetch(id: &str, format: &str) -> Result<Chosen, String> {
    let exe = crate::tools::ytdlp().ok_or("yt-dlp isn't installed")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["-J", "--no-playlist", "--no-warnings", "--encoding", "utf-8", "-f", format]);
    if let Some(js) = crate::tools::js_runtime() {
        cmd.args(["--js-runtimes", js]);
    }
    static RUN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let cookies = crate::auth::tool_cookie_file(&format!("ytdlp-{}", RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    if let Some(c) = &cookies {
        cmd.arg("--cookies").arg(c);
    }
    cmd.arg(crate::yt::watch_url(id));
    let out = cmd.stdin(std::process::Stdio::null()).creation_flags(crate::tools::NO_WINDOW).output();
    if let Some(c) = &cookies {
        let _ = std::fs::remove_file(c);
    }
    let out = out.map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp failed").replace("ERROR: ", ""));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    parse_ytdlp(&v)
}

fn parse_ytdlp(v: &Value) -> Result<Chosen, String> {
    let s = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let url_of = |f: &Value| {
        // HLS: the playlist, which mpv reads itself
        if s(f, "protocol").starts_with("m3u8") { f.get("manifest_url").and_then(Value::as_str).map(str::to_string).filter(|u| !u.is_empty()).unwrap_or_else(|| s(f, "url")) } else { s(f, "url") }
    };
    let available_at = v
        .get("requested_formats")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|f| f.get("available_at").and_then(Value::as_f64)).fold(0.0, f64::max))
        .unwrap_or_else(|| v.get("available_at").and_then(Value::as_f64).unwrap_or(0.0));
    let (main, audio, ua) = match v.get("requested_formats").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => {
            let video = list.iter().find(|f| s(f, "vcodec") != "none").unwrap_or(&list[0]);
            let audio = list.iter().find(|f| s(f, "vcodec") == "none" && !std::ptr::eq(*f, video));
            (url_of(video), audio.map(url_of), video.pointer("/http_headers/User-Agent").and_then(Value::as_str).unwrap_or("").to_string())
        }
        _ => (url_of(v), None, v.pointer("/http_headers/User-Agent").and_then(Value::as_str).unwrap_or("").to_string()),
    };
    if main.is_empty() {
        return Err("no playable streams".into());
    }
    let mut subs = vec![];
    for (key, auto) in [("subtitles", false), ("automatic_captions", true)] {
        for (lang, tracks) in v.get(key).and_then(Value::as_object).into_iter().flatten() {
            // automatic captions come translated into every language: keep the useful ones
            let wanted = lang.starts_with("en") || lang.starts_with("he") || lang.starts_with("iw");
            if (auto && !wanted) || (!auto && lang.contains("-orig")) {
                continue;
            }
            if let Some(t) = tracks.as_array().into_iter().flatten().find(|t| s(t, "ext") == "vtt") {
                let name = if auto { format!("{} (auto-generated)", s(t, "name")) } else { s(t, "name") };
                subs.push((lang.clone(), name, s(t, "url"), auto));
            }
        }
    }
    // a live stream: its playlist of all qualities (the "variant" one), for playing it from
    // the start and measuring how far back it goes
    let live_hls = (v.get("is_live").and_then(Value::as_bool) == Some(true))
        .then(|| v.get("manifest_url").and_then(Value::as_str).map(str::to_string).filter(|u| u.contains("hls")).unwrap_or_else(|| main.clone()))
        .filter(|u| u.contains("hls"));
    Ok(Chosen { main, audio, subs, user_agent: ua, available_at, from_start: false, gain_db: 0.0, live_hls })
}

// ------------------------------------------------------------------ lookups

/// The quick lookup (iOS API).
fn ios(id: &str) -> Result<Info, String> {
    cached(ios_cache(), id, Duration::from_secs(10), || ios_fetch(id))
}

fn known_ios(id: &str) -> bool {
    matches!(ios_cache().lock().unwrap_or_else(|e| e.into_inner()).get(id), Some(Slot::Pending) | Some(Slot::Ready(_, Ok(_))))
}

/// Starts looking up a video's streams in the background. With a yt-dlp `format`, also runs
/// yt-dlp when the quick way fails (for the video that plays next; not for every hovered
/// thumbnail).
pub fn prefetch(id: &str, format: Option<&str>) {
    if id.is_empty() || known_ios(id) && format.is_none() {
        return;
    }
    let (id, format) = (id.to_string(), format.map(str::to_string));
    std::thread::spawn(move || {
        if ios(&id).is_err() {
            if let Some(f) = format {
                let _ = ytdlp(&id, &f);
            }
        }
    });
}

/// Preview frames for the seek bar: sprite sheets of small frames, from the player answer.
#[derive(Clone, Debug)]
pub struct Storyboard {
    /// sheet URL with `$M` for the sheet number
    template: String,
    pub w: u32,
    pub h: u32,
    count: u32,
    cols: u32,
    rows: u32,
    /// milliseconds per frame; 0 = spread evenly over the video
    interval: u32,
}

impl Storyboard {
    /// `base|w#h#count#cols#rows#interval#name#sigh|…`, one `|` part per size; takes the largest.
    fn parse(spec: &str) -> Option<Storyboard> {
        let mut parts = spec.split('|');
        let base = parts.next()?;
        let levels: Vec<&str> = parts.collect();
        let (level, l) = levels.iter().enumerate().last()?;
        let f: Vec<&str> = l.split('#').collect();
        if f.len() < 8 {
            return None;
        }
        let n = |i: usize| f[i].parse::<u32>().ok();
        let url = base.replace("$L", &level.to_string()).replace("$N", f[6]);
        Some(Storyboard {
            template: format!("{url}{}sigh={}", if url.contains('?') { '&' } else { '?' }, f[7]),
            w: n(0)?,
            h: n(1)?,
            count: n(2)?.max(1),
            cols: n(3)?.max(1),
            rows: n(4)?.max(1),
            interval: n(5)?,
        })
    }

    /// The sheet URL and the frame's column and row there, at `t` seconds of a `dur`-long video.
    pub fn frame(&self, t: f64, dur: f64) -> (String, u32, u32) {
        let i = if self.interval > 0 {
            (t * 1000.0 / self.interval as f64) as u32
        } else {
            (t / dur.max(1.0) * self.count as f64) as u32
        }
        .min(self.count - 1);
        let per = self.cols * self.rows;
        let cell = i % per;
        (self.template.replace("$M", &(i / per).to_string()), cell % self.cols, cell / self.cols)
    }
}

/// The seek bar previews of a video whose streams were looked up.
pub fn storyboard(id: &str) -> Option<Storyboard> {
    match ios_cache().lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        Some(Slot::Ready(_, Ok(i))) => i.storyboard.clone(),
        _ => None,
    }
}

fn live_dvr_map() -> &'static Mutex<HashMap<String, (f64, Instant)>> {
    static M: OnceLock<Mutex<HashMap<String, (f64, Instant)>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// How many seconds of a live stream can be rewound (from its oldest kept part to now), once
/// `probe_dvr` or a from-the-start load has measured it.
pub fn live_dvr(id: &str) -> Option<f64> {
    live_dvr_map().lock().unwrap_or_else(|e| e.into_inner()).get(id).map(|(total, at)| total + at.elapsed().as_secs_f64())
}

/// Measures how far back a live stream can be rewound (in the background of live playback).
pub fn probe_dvr(id: &str, pref: &Pref) {
    if let Some((hls, ua)) = live_source(id) {
        let _ = live_from_start(id, &hls, &ua, pref, 0.0);
    }
}

/// A live stream's HLS playlist and the user agent its URLs were made for, from whichever
/// lookup found it: the quick one, or yt-dlp's (the quick one is refused when YouTube wants
/// a sign-in to prove we're not a bot).
fn live_source(id: &str) -> Option<(String, String)> {
    if let Some(Slot::Ready(_, Ok(i))) = ios_cache().lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        if let (true, Some(h)) = (i.live, &i.hls) {
            return Some((h.clone(), i.ua.to_string()));
        }
    }
    let prefix = format!("{id}|");
    ytdlp_cache().lock().unwrap_or_else(|e| e.into_inner()).iter().find_map(|(k, (at, r))| match r {
        Some(Ok(c)) if k.starts_with(&prefix) && at.elapsed() < TTL => c.live_hls.clone().map(|h| (h, c.user_agent.clone())),
        _ => None,
    })
}

/// True when the video was looked up and is live right now.
pub fn is_live(id: &str) -> bool {
    live_source(id).is_some()
}

/// A video's caption tracks, when its streams were looked up: (language, name, url, auto).
pub fn caption_tracks(id: &str) -> Vec<(String, String, String, bool)> {
    if let Some(Slot::Ready(_, Ok(i))) = ios_cache().lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        if !i.subs.is_empty() {
            return i.subs.clone();
        }
    }
    let prefix = format!("{id}|");
    ytdlp_cache().lock().unwrap_or_else(|e| e.into_inner()).iter().find_map(|(k, (_, r))| match r {
        Some(Ok(c)) if k.starts_with(&prefix) && !c.subs.is_empty() => Some(c.subs.clone()),
        _ => None,
    }).unwrap_or_default()
}

/// The lines of a caption track, for the transcript: (start in seconds, text).
pub fn transcript(url: &str) -> Result<Vec<(f64, String)>, String> {
    let url = if url.contains("fmt=") {
        let (a, b) = url.split_once("fmt=").unwrap_or((url, ""));
        format!("{a}fmt=json3{}", b.find('&').map_or("", |i| &b[i..]))
    } else {
        format!("{url}&fmt=json3")
    };
    let mut r = agent().get(&url).call().map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let body = r.body_mut().with_config().limit(16 << 20).read_to_string().map_err(|e| e.to_string())?;
    if body.trim().is_empty() {
        return Err("YouTube sent an empty transcript".into());
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    Ok(json3_lines(&v))
}

/// YouTube's json3 captions: an event per line (auto-generated ones a word per segment, and
/// events that only break the line).
fn json3_lines(v: &Value) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = vec![];
    for e in v.get("events").and_then(Value::as_array).into_iter().flatten() {
        let Some(segs) = e.get("segs").and_then(Value::as_array) else { continue };
        let text: String = segs.iter().filter_map(|s| s.get("utf8").and_then(Value::as_str)).collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        let t = e.get("tStartMs").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0;
        // (an event that adds to the line before it)
        match out.last_mut() {
            Some(last) if e.get("aAppend").is_some() => {
                last.1.push(' ');
                last.1.push_str(&text);
            }
            _ => out.push((t, text)),
        }
    }
    out
}

/// Forgets a video's streams (after they failed to play).
pub fn forget(id: &str) {
    ios_cache().lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    ytdlp_cache().lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| !k.starts_with(&format!("{id}|")));
}

/// YouTube's player turns a video louder than its loudness target down by the difference,
/// and never turns a quiet one up: the volume change for `loudness` dB above the target.
fn normalize_gain(loudness: Option<f64>) -> f64 {
    -loudness.unwrap_or(0.0).clamp(0.0, 30.0)
}

/// Whether a format's `xtags` (URL-safe base64 of key/value pairs) mark it as the
/// dynamic-range-compressed ("stable volume") audio: its `drc` key, once decoded.
fn xtags_say_drc(xtags: &str) -> bool {
    let decoded = base64_url(xtags.trim_end_matches('='));
    decoded.windows(3).any(|w| w == b"drc")
}

/// URL-safe base64 without padding; characters outside the alphabet are skipped.
fn base64_url(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'-' | b'+' => Some(62),
        b'_' | b'/' => Some(63),
        _ => None,
    };
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for v in s.bytes().filter_map(val) {
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn codec_rank(c: &str) -> i32 {
    // hardware decoding handles all of these; VP9 gives the best quality per bit after AV1
    if c.starts_with("av01") {
        3
    } else if c.starts_with("vp9") || c.starts_with("vp09") {
        2
    } else if c.starts_with("avc1") {
        1
    } else {
        0
    }
}

impl Info {
    pub fn choose(&self, p: &Pref) -> Option<Chosen> {
        let gain_db = if p.normalize { normalize_gain(self.loudness) } else { 0.0 };
        let make = |main: String, audio: Option<String>| Chosen { main, audio, subs: self.subs.clone(), user_agent: self.ua.into(), available_at: 0.0, from_start: false, gain_db, live_hls: None };
        if self.live {
            return self.hls.clone().map(|h| make(h, None));
        }
        if self.formats.is_empty() {
            // the web API's HLS: audio and video together (audio only: the smallest picture)
            let max = if p.audio_only { 1 } else { p.max_height as u64 };
            return pick_variant(&self.variants, max).map(|i| make(self.variants[i].1.clone(), None));
        }
        let audio = self
            .formats
            .iter()
            .filter(|f| !f.video && !f.drc)
            .max_by_key(|f| (f.default_audio, f.codec.starts_with("opus"), f.bitrate))
            .or_else(|| self.formats.iter().filter(|f| !f.video).max_by_key(|f| f.bitrate))?;
        if p.audio_only {
            return Some(make(audio.url.clone(), None));
        }
        let ok_codec = |f: &Format| match p.codec {
            Codec::Any => true,
            Codec::NoAv1 => !f.codec.starts_with("av01"),
            Codec::H264 => f.codec.starts_with("avc1"),
        };
        let max = if p.max_height == 0 { u64::MAX } else { p.max_height as u64 };
        let pick = |strict: bool| {
            self.formats
                .iter()
                .filter(|f| f.video && f.height <= max && (!strict || ok_codec(f)))
                .max_by_key(|f| (f.height, f.fps.min(60), codec_rank(&f.codec), f.bitrate))
        };
        let video = pick(true).or_else(|| pick(false)).or_else(|| self.formats.iter().filter(|f| f.video).min_by_key(|f| f.height))?;
        Some(make(video.url.clone(), Some(audio.url.clone())))
    }
}

/// Streams for a video in the user's preferred quality: the quick way, else through yt-dlp
/// with the same preferences as a format selector.
pub fn resolve(id: &str, pref: &Pref, format: &str, start: f64) -> Result<Chosen, String> {
    WANT_HEIGHT.store(if pref.max_height == 0 { 1080 } else { pref.max_height as u64 }, std::sync::atomic::Ordering::Relaxed);
    let info = ios(id).ok();
    if pref.live_from_start {
        // the live playlist: from the quick lookup, else from yt-dlp's (cached from playing live)
        let src = live_source(id).or_else(|| {
            let _ = info.is_none().then(|| ytdlp(id, format));
            live_source(id)
        });
        if let Some((hls, ua)) = src {
            if let Some(c) = live_from_start(id, &hls, &ua, pref, start)? {
                return Ok(c);
            }
            // caught up with the live edge: just play live
        }
    }
    match info.and_then(|i| i.choose(pref)) {
        Some(c) => Ok(c),
        None => {
            let c = ytdlp(id, format)?;
            // wait until the stream server accepts the URLs (usually long past when prefetched)
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let wait = (c.available_at - now + 0.3).clamp(0.0, 15.0);
            if wait > 0.0 && c.available_at > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(wait));
            }
            Ok(c)
        }
    }
}

// ------------------------------------------------------------------ live from the start

/// Where each live stream's oldest kept segment is (found once, by bisection).
fn live_earliest() -> &'static Mutex<HashMap<String, u64>> {
    static M: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// A live stream from its beginning: YouTube's live playlist only lists the last hour, but
/// older segments stay fetchable by number. This writes a seekable playlist (a "recording")
/// from the oldest kept segment up to now. `None` when there isn't at least half a minute
/// past `start` (seconds into that recording): then the caller just plays live.
fn live_from_start(id: &str, hls: &str, ua: &str, p: &Pref, start: f64) -> Result<Option<Chosen>, String> {
    let get = |u: &str| -> Result<String, String> {
        let mut r = agent().get(u).header("User-Agent", ua).call().map_err(|e| e.to_string())?;
        if r.status() != 200 {
            return Err(format!("HTTP {}", r.status().as_u16()));
        }
        r.body_mut().with_config().limit(32 << 20).read_to_string().map_err(|e| e.to_string())
    };
    let master = get(hls)?;
    // the variant closest to the preferred height (from below)
    let max = if p.max_height == 0 { u64::MAX } else { p.max_height as u64 };
    let mut variants: Vec<(u64, String)> = vec![];
    let mut lines = master.lines();
    while let Some(l) = lines.next() {
        if let Some(attrs) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            let h = attrs.split("RESOLUTION=").nth(1).and_then(|r| r.split(',').next()).and_then(|r| r.split('x').nth(1)).and_then(|h| h.parse().ok()).unwrap_or(0);
            if let Some(u) = lines.by_ref().find(|u| !u.starts_with('#') && !u.trim().is_empty()) {
                variants.push((h, u.trim().to_string()));
            }
        }
    }
    let variant = variants.iter().filter(|v| v.0 <= max).max_by_key(|v| v.0).or_else(|| variants.iter().min_by_key(|v| v.0)).ok_or("no live variants")?;
    let pl = get(&variant.1)?;
    let first_sq: u64 = pl.lines().find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:")).and_then(|n| n.trim().parse().ok()).ok_or("no media sequence")?;
    let seg_dur: f64 = pl.lines().find_map(|l| l.strip_prefix("#EXTINF:")).and_then(|d| d.split(',').next()).and_then(|d| d.parse().ok()).unwrap_or(5.0);
    let segs: Vec<&str> = pl.lines().filter(|l| l.starts_with("http")).collect();
    let last_sq = first_sq + segs.len().max(1) as u64 - 1;
    // segment URLs are `…/sq/<n>/…`
    let tmpl = segs.first().ok_or("empty live playlist")?;
    let mark = format!("/sq/{first_sq}/");
    let at = tmpl.find(&mark).ok_or("unexpected segment URLs")?;
    let (pre, post) = (&tmpl[..at], &tmpl[at + mark.len()..]);
    let url = |sq: u64| format!("{pre}/sq/{sq}/{post}");
    let earliest = {
        let known = live_earliest().lock().unwrap_or_else(|e| e.into_inner()).get(id).copied();
        match known {
            Some(e) if e <= first_sq => e,
            _ => {
                let kept = |sq: u64| {
                    agent().get(&url(sq)).header("Range", "bytes=0-0").header("User-Agent", ua).call().map(|r| matches!(r.status().as_u16(), 200 | 206)).unwrap_or(false)
                };
                let e = if kept(0) {
                    0
                } else {
                    let (mut lo, mut hi) = (0, first_sq);
                    while hi - lo > 1 {
                        let mid = lo + (hi - lo) / 2;
                        if kept(mid) { hi = mid } else { lo = mid }
                    }
                    hi
                };
                live_earliest().lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), e);
                e
            }
        }
    };
    let total = (last_sq + 1 - earliest) as f64 * seg_dur;
    live_dvr_map().lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), (total, Instant::now()));
    if start > 0.0 && total < start + 30.0 {
        return Ok(None);
    }
    let mut m = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MEDIA-SEQUENCE:{earliest}\n", seg_dur.ceil());
    for sq in earliest..=last_sq {
        m.push_str(&format!("#EXTINF:{seg_dur:.3},\n{}\n", url(sq)));
    }
    m.push_str("#EXT-X-ENDLIST\n");
    let path = crate::store::cache_dir().join(format!("live-{id}.m3u8"));
    std::fs::write(&path, m).map_err(|e| e.to_string())?;
    Ok(Some(Chosen { main: path.to_string_lossy().into_owned(), audio: None, subs: vec![], user_agent: ua.into(), available_at: 0.0, from_start: true, gain_db: 0.0, live_hls: Some(hls.into()) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_videos_are_turned_down_quiet_ones_left() {
        assert_eq!(super::normalize_gain(Some(6.5)), -6.5);
        assert_eq!(super::normalize_gain(Some(-9.67)), 0.0);
        assert_eq!(super::normalize_gain(None), 0.0);
    }

    #[test]
    fn drc_is_read_from_decoded_xtags() {
        // "acont"="original", "lang"="en-US": not DRC
        assert!(!super::xtags_say_drc("ChEKBWFjb250EghvcmlnaW5hbAoNCgRsYW5nEgVlbi1VUw"));
        // "drc"="1"
        assert!(super::xtags_say_drc("CggKA2RyYxIBMQ"));
        assert_eq!(super::base64_url("aGVsbG8"), b"hello");
    }

    #[test]
    fn transcript_lines() {
        let v = json!({"events": [
            {"tStartMs": 0, "dDurationMs": 4000, "id": 1, "wpWinPosId": 1},
            {"tStartMs": 1200, "dDurationMs": 3000, "wWinId": 1, "segs": [{"utf8": "never"}, {"utf8": " gonna", "tOffsetMs": 400}]},
            {"tStartMs": 3100, "dDurationMs": 900, "wWinId": 1, "aAppend": 1, "segs": [{"utf8": "\n"}]},
            {"tStartMs": 4200, "dDurationMs": 2000, "segs": [{"utf8": "give you\nup"}]},
            {"tStartMs": 6200, "dDurationMs": 2000, "aAppend": 1, "segs": [{"utf8": "again"}]}
        ]});
        assert_eq!(json3_lines(&v), vec![(1.2, "never gonna".to_string()), (4.2, "give you up again".to_string())]);
    }

    #[test]
    fn storyboard_spec() {
        let sb = Storyboard::parse("https://i.ytimg.com/sb/X/storyboard3_L$L/$N.jpg?sqp=a|48#27#100#10#10#0#default#rs$A|80#45#400#10#10#10000#M$M#rs$B|160#90#400#5#5#10000#M$M#rs$C").unwrap();
        assert_eq!((sb.w, sb.h), (160, 90));
        // 10 s per frame, 25 per sheet: 4 min 20 s is frame 26 = sheet 1, cell 1
        let (url, c, r) = sb.frame(260.0, 4000.0);
        assert_eq!(url, "https://i.ytimg.com/sb/X/storyboard3_L2/M1.jpg?sqp=a&sigh=rs$C");
        assert_eq!((c, r), (1, 0));
    }

    #[test]
    #[ignore]
    fn live_from_start_live() {
        let id = std::env::var("LIVE_ID").unwrap();
        let pref = Pref { max_height: 1080, codec: Codec::NoAv1, audio_only: false, live_from_start: true, normalize: true };
        let t = Instant::now();
        let c = resolve(&id, &pref, "b", 0.0).unwrap();
        println!("{id}: {:?} from_start={} {}", t.elapsed(), c.from_start, c.main);
        let t = Instant::now();
        resolve(&id, &pref, "b", 0.0).unwrap();
        println!("  again {:?}", t.elapsed());
    }

    #[test]
    #[ignore]
    fn transcript_live() {
        let pref = Pref { max_height: 720, codec: Codec::NoAv1, audio_only: false, live_from_start: false, normalize: true };
        for id in std::env::var("VIDS").unwrap_or("dQw4w9WgXcQ,jNQXAC9IVRw".into()).split(',') {
            let _ = resolve(id, &pref, "b", 0.0);
            let tracks = caption_tracks(id);
            println!("{id}: {} tracks {:?}", tracks.len(), tracks.iter().map(|t| (&t.0, t.3)).collect::<Vec<_>>());
            let t = &tracks[crate::player::pick_sub(&tracks).unwrap_or(0)];
            let lines = transcript(&t.2).unwrap();
            println!("  {} lines, first {:?}", lines.len(), &lines[..lines.len().min(3)]);
            assert!(lines.len() > 3);
            for t in tracks.iter().filter(|t| t.0.starts_with("de")) {
                let lines = transcript(&t.2).unwrap();
                println!("  {}: {:?}", t.1, &lines[..lines.len().min(3)]);
            }
            if let Some(a) = tracks.iter().find(|t| t.3) {
                let lines = transcript(&a.2).unwrap();
                println!("  auto: {} lines, first {:?}", lines.len(), &lines[..lines.len().min(4)]);
            }
        }
    }

    #[test]
    #[ignore]
    fn resolve_live() {
        let pref = Pref { max_height: 1080, codec: Codec::NoAv1, audio_only: false, live_from_start: false, normalize: true };
        let f = "bv*[height<=1080][vcodec!^=av01]+ba/bv*[height<=1080]+ba/b[height<=1080]/b";
        for id in ["vhkr_1Kdruw","qNel-BQN9no","iUz737-h6wg","IzISFlKSMFU","01D0twlk36o","qqMEwMBKwTc","S4vpM_o2wqE"] {
            let t = Instant::now();
            let c = resolve(id, &pref, f, 0.0).unwrap();
            println!("{id}: {:?} ua={} subs={} audio={}", t.elapsed(), &c.user_agent[..12], c.subs.len(), c.audio.is_some());
            assert!(c.main.contains("googlevideo"));
            let t = Instant::now();
            resolve(id, &pref, f, 0.0).unwrap();
            println!("  cached {:?}", t.elapsed());
        }
    }
}

#[cfg(test)]
mod web_live {
    use super::*;

    #[test]
    #[ignore]
    fn resolve_signed_in() {
        crate::auth::load();
        let pref = Pref { max_height: 1440, codec: Codec::NoAv1, audio_only: false, live_from_start: false, normalize: true };
        for id in std::env::var("VIDS").unwrap_or("aqz-KE-bpKQ".into()).split(',') {
            let t = Instant::now();
            let c = resolve(id, &pref, "b", 0.0);
            println!("{id}: {:?} {:?}", t.elapsed(), c.as_ref().map(|c| (c.main.chars().take(90).collect::<String>(), c.subs.len(), is_live(id))));
        }
    }
}

#[cfg(test)]
mod probe_one {
    #[test]
    #[ignore]
    fn probe_video() {
        let id = std::env::var("VID").unwrap();
        for c in [&super::IOS, &super::IOS_PRODUCER] {
            match super::ios_player(&id, c) {
                Ok((i, ok)) => println!("{}: ok={ok} live={} formats={} hls={}", c.version, i.live, i.formats.len(), i.hls.is_some()),
                Err(e) => println!("{}: ERR {e}", c.version),
            }
        }
    }
}
