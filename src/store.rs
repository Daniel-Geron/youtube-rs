//! Everything the app keeps on disk, in `%APPDATA%\youtube-rs`: settings, subscriptions,
//! watch history, resume positions, Watch later and the cached subscription feed.

use crate::ext::{Category, SegAction};
use crate::yt::{ChannelItem, Video};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("youtube-rs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("youtube-rs").join("cache");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemePref {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Codec {
    /// whatever YouTube offers in the best quality
    Any,
    /// VP9 or H.264, never AV1 (AV1 is heavy without a GPU that decodes it)
    #[default]
    NoAv1,
    /// H.264 only: lightest to decode, but at most 1080p
    H264,
}

/// How titles are capitalized (DeArrow's title formatting).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TitleFormat {
    /// as written
    Off,
    /// "How NASA Built the James Webb Telescope" (DeArrow's default)
    #[default]
    TitleCase,
    /// "How NASA built the James Webb telescope"
    SentenceCase,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePref,
    /// size of everything in the window (1 = 100 %)
    pub zoom: f32,
    /// the video's colors glowing around the player and tinting the page
    pub ambient: bool,
    /// the sidebar's rows in the user's order (keys from [`NAV`]; dragged into place)
    pub nav_order: Vec<String>,
    // --- player (Enhancer for YouTube / Improve YouTube)
    /// highest video height to play (0 = best available)
    pub quality: u32,
    pub codec: Codec,
    pub audio_only: bool,
    pub volume: f64,
    pub autoplay: bool,
    pub resume: bool,
    pub captions: bool,
    pub caption_lang: String,
    /// the wheel over the video changes the volume instead of scrolling the page (off by
    /// default; saved under a new name so the old default-on value doesn't carry over)
    #[serde(rename = "wheel_over_video_volume")]
    pub wheel_volume: bool,
    pub miniplayer: bool,
    /// the video shrinks while you read the comments
    pub shrink_video: bool,
    /// the player's clock counts down (time left) instead of up
    pub time_left: bool,
    pub theater: bool,
    pub loop_video: bool,
    pub hwdec: bool,
    /// loud videos turned down to YouTube's loudness target, like YouTube's own player
    pub normalize_volume: bool,
    pub screenshot_dir: String,
    pub download_dir: String,
    pub always_on_top: bool,
    /// where the pop-out player was last (screen pixels: x, y, w, h)
    #[serde(default)]
    pub popout_rect: Option<[i32; 4]>,
    // --- Video Speed Controller
    pub default_speed: f64,
    pub remember_speed: bool,
    pub last_speed: f64,
    pub speed_step: f64,
    pub preferred_speed: f64,
    pub seek_step: f64,
    pub speed_overlay: bool,
    // --- SponsorBlock
    pub sponsorblock: bool,
    pub sb: HashMap<Category, SegAction>,
    // --- Return YouTube Dislike
    pub dislikes: bool,
    // --- DeArrow
    pub dearrow_titles: bool,
    pub dearrow_thumbs: bool,
    /// a frame from the video when nobody submitted a thumbnail (DeArrow's default)
    pub dearrow_frames: bool,
    pub title_format: TitleFormat,
    // --- Unhook
    pub hide_home: bool,
    pub hide_related: bool,
    pub hide_comments: bool,
    pub hide_shorts: bool,
    pub hide_mixes: bool,
    pub hide_description: bool,
    pub hide_end_suggestions: bool,
    pub hide_watched: bool,
    pub hide_live: bool,
    // --- account (signed in)
    /// count what you watch here in your YouTube history (improves your recommendations)
    pub yt_history: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemePref::Dark,
            zoom: 1.0,
            quality: 1080,
            codec: Codec::NoAv1,
            audio_only: false,
            volume: 80.0,
            autoplay: false,
            resume: true,
            captions: false,
            caption_lang: "en".into(),
            wheel_volume: false,
            miniplayer: true,
            shrink_video: true,
            time_left: false,
            theater: false,
            loop_video: false,
            hwdec: true,
            normalize_volume: true,
            screenshot_dir: String::new(),
            download_dir: String::new(),
            always_on_top: false,
            popout_rect: None,
            default_speed: 1.0,
            remember_speed: true,
            last_speed: 1.0,
            speed_step: 0.1,
            preferred_speed: 1.8,
            seek_step: 10.0,
            speed_overlay: true,
            ambient: true,
            nav_order: vec![],
            sponsorblock: true,
            sb: Category::ALL.iter().map(|c| (*c, c.default_action())).collect(),
            dislikes: true,
            dearrow_titles: true,
            dearrow_thumbs: true,
            dearrow_frames: true,
            title_format: TitleFormat::TitleCase,
            hide_home: false,
            hide_related: false,
            hide_comments: false,
            hide_shorts: false,
            hide_mixes: true,
            hide_description: false,
            hide_end_suggestions: false,
            hide_watched: false,
            hide_live: false,
            yt_history: true,
        }
    }
}

/// The zoom levels, as browsers have them.
const ZOOMS: [f32; 11] = [0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

/// The next zoom level up or down.
pub fn zoom_step(zoom: f32, up: bool) -> f32 {
    if up {
        ZOOMS.iter().copied().find(|z| *z > zoom + 0.01).unwrap_or(2.0)
    } else {
        ZOOMS.iter().rev().copied().find(|z| *z < zoom - 0.01).unwrap_or(0.5)
    }
}

impl Settings {
    pub fn sb_action(&self, c: Category) -> SegAction {
        if !self.sponsorblock {
            return SegAction::Off;
        }
        self.sb.get(&c).copied().unwrap_or_else(|| c.default_action())
    }

    /// What the fast stream lookup should pick.
    pub fn stream_pref(&self) -> crate::streams::Pref {
        crate::streams::Pref { max_height: self.quality, codec: self.codec, audio_only: self.audio_only, live_from_start: false, normalize: self.normalize_volume }
    }

    /// yt-dlp format selector for mpv.
    pub fn ytdl_format(&self) -> String {
        if self.audio_only {
            return "ba/b".into();
        }
        let h = if self.quality == 0 { String::new() } else { format!("[height<={}]", self.quality) };
        let codec = match self.codec {
            Codec::Any => "",
            Codec::NoAv1 => "[vcodec!^=av01]",
            Codec::H264 => "[vcodec^=avc1]",
        };
        format!("bv*{h}{codec}+ba/bv*{h}+ba/b{h}/b")
    }

    pub fn screenshots(&self) -> PathBuf {
        if !self.screenshot_dir.is_empty() {
            return PathBuf::from(&self.screenshot_dir);
        }
        let pics = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Pictures");
        pics.join("YouTube Screenshots")
    }

    pub fn downloads(&self) -> PathBuf {
        if self.download_dir.is_empty() { crate::tools::downloads_dir() } else { PathBuf::from(&self.download_dir) }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub video: Video,
    pub at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub subs: Vec<ChannelItem>,
    pub history: Vec<HistoryEntry>,
    pub watch_later: Vec<Video>,
    /// resume positions and watched fraction, per video
    pub positions: HashMap<String, (f64, f64)>,
    /// "Not interested": never shown in the feed again
    pub hidden: HashSet<String>,
    pub searches: Vec<String>,
}

impl Library {
    pub fn subscribed(&self, channel_id: &str) -> bool {
        self.subs.iter().any(|s| s.id == channel_id)
    }

    pub fn add_history(&mut self, v: &Video) {
        self.history.retain(|h| h.video.id != v.id);
        self.history.insert(0, HistoryEntry { video: v.clone(), at: chrono::Utc::now().timestamp() });
        self.history.truncate(3000);
    }

    /// 0..1 how much of the video was watched
    pub fn progress(&self, id: &str) -> f32 {
        self.positions.get(id).map(|(pos, dur)| if *dur > 0.0 { (pos / dur).clamp(0.0, 1.0) as f32 } else { 0.0 }).unwrap_or(0.0)
    }

    pub fn watched(&self, id: &str) -> bool {
        self.progress(id) > 0.9
    }

    pub fn add_search(&mut self, q: &str) {
        self.searches.retain(|s| !s.eq_ignore_ascii_case(q));
        self.searches.insert(0, q.to_string());
        self.searches.truncate(30);
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Feed {
    pub videos: Vec<Video>,
    pub updated: i64,
}

/// (a byte-order mark, as Notepad may add, is fine)
fn load<T: Default + for<'a> Deserialize<'a>>(name: &str) -> T {
    std::fs::read(data_dir().join(name)).ok().and_then(|b| serde_json::from_slice(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&b)).ok()).unwrap_or_default()
}

fn save<T: Serialize>(name: &str, v: &T) {
    let path = data_dir().join(name);
    let tmp = path.with_extension("tmp");
    if let Ok(b) = serde_json::to_vec(v) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub fn load_settings() -> Settings {
    load("settings.json")
}
pub fn save_settings(s: &Settings) {
    save("settings.json", s)
}
pub fn load_library() -> Library {
    load("library.json")
}
pub fn save_library(l: &Library) {
    save("library.json", l)
}
pub fn load_feed() -> Feed {
    load("feed.json")
}
pub fn save_feed(f: &Feed) {
    save("feed.json", f)
}

/// Subscriptions from a Google Takeout `subscriptions.csv` (Channel Id, Channel Url, Channel Title)
/// or from a NewPipe / FreeTube export (JSON).
pub fn parse_subscription_file(bytes: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = vec![];
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
        // NewPipe: {"subscriptions":[{"url":".../channel/UC..","name":".."}]}
        for e in v.get("subscriptions").and_then(|s| s.as_array()).into_iter().flatten() {
            let url = e.get("url").and_then(|u| u.as_str()).unwrap_or("");
            let name = e.get("name").and_then(|u| u.as_str()).unwrap_or("");
            if let Some(id) = url.rsplit('/').next().filter(|i| i.starts_with("UC")) {
                out.push((id.to_string(), name.to_string()));
            }
        }
        return out;
    }
    for line in text.lines() {
        // FreeTube .db lines are JSON objects with "id" and "name"
        if line.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                for s in v.get("subscriptions").and_then(|s| s.as_array()).into_iter().flatten() {
                    let id = s.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let name = s.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    if id.starts_with("UC") {
                        out.push((id.to_string(), name.to_string()));
                    }
                }
            }
            continue;
        }
        let cols: Vec<&str> = line.splitn(3, ',').collect();
        if cols.len() == 3 && cols[0].starts_with("UC") {
            out.push((cols[0].to_string(), cols[2].trim().trim_matches('"').to_string()));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|(id, _)| seen.insert(id.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takeout_csv() {
        let csv = "Channel Id,Channel Url,Channel Title\nUCabc,http://www.youtube.com/channel/UCabc,Some Channel\nUCdef,http://www.youtube.com/channel/UCdef,\"Other, Inc\"\n";
        let subs = parse_subscription_file(csv.as_bytes());
        assert_eq!(subs, vec![("UCabc".into(), "Some Channel".into()), ("UCdef".into(), "Other, Inc".into())]);
    }

    #[test]
    fn zoom_levels() {
        assert_eq!((zoom_step(1.0, true), zoom_step(1.0, false)), (1.1, 0.9));
        assert_eq!((zoom_step(2.0, true), zoom_step(0.5, false)), (2.0, 0.5));
        // settings saved before there was a zoom
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap().zoom, 1.0);
    }

    #[test]
    fn format_selector() {
        let mut s = Settings::default();
        assert_eq!(s.ytdl_format(), "bv*[height<=1080][vcodec!^=av01]+ba/bv*[height<=1080]+ba/b[height<=1080]/b");
        s.audio_only = true;
        assert_eq!(s.ytdl_format(), "ba/b");
    }
}

/// The sidebar's rows, in their default order.
pub const NAV: [&str; 8] = ["home", "subs", "history", "later", "liked", "playlists", "downloads", "settings"];

/// The sidebar's order: the saved one (unknown keys dropped), then any rows it doesn't have
/// yet in their default places.
pub fn nav_order(saved: &[String]) -> Vec<&'static str> {
    let mut o: Vec<&'static str> = saved.iter().filter_map(|k| NAV.iter().find(|n| **n == k.as_str()).copied()).collect();
    o.dedup_by(|a, b| a == b);
    for (i, n) in NAV.iter().enumerate() {
        if !o.contains(n) {
            o.insert(i.min(o.len()), n);
        }
    }
    o
}
