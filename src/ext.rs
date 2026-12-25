//! The community services behind the browser extensions this app has built in:
//! Return YouTube Dislike, SponsorBlock and DeArrow.

use crate::yt::{agent, get_text};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

// ------------------------------------------------------------------ Return YouTube Dislike

#[derive(Clone, Debug, Default)]
pub struct Votes {
    pub likes: i64,
    pub dislikes: i64,
}

pub fn votes(id: &str) -> Option<Votes> {
    let body = get_text(&format!("https://returnyoutubedislikeapi.com/votes?videoId={id}")).ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    Some(Votes { likes: v.get("likes")?.as_i64()?, dislikes: v.get("dislikes")?.as_i64()? })
}

/// 1234567 → "1.2M", like YouTube's buttons.
pub fn compact(n: i64) -> String {
    let f = n as f64;
    let fmt = |x: f64, suf: &str| {
        if x < 10.0 {
            let s = format!("{:.1}", (x * 10.0).floor() / 10.0);
            format!("{}{suf}", s.trim_end_matches(".0"))
        } else {
            format!("{}{suf}", x.floor() as i64)
        }
    };
    if f >= 1e9 {
        fmt(f / 1e9, "B")
    } else if f >= 1e6 {
        fmt(f / 1e6, "M")
    } else if f >= 1e3 {
        fmt(f / 1e3, "K")
    } else {
        n.to_string()
    }
}

// ------------------------------------------------------------------ SponsorBlock

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Category {
    Sponsor,
    SelfPromo,
    Interaction,
    Intro,
    Outro,
    Preview,
    MusicOfftopic,
    Filler,
    Highlight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SegAction {
    /// skip automatically
    Skip,
    /// only mark it on the seek bar (and offer a skip button)
    Show,
    Off,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Self::Sponsor,
        Self::SelfPromo,
        Self::Interaction,
        Self::Intro,
        Self::Outro,
        Self::Preview,
        Self::MusicOfftopic,
        Self::Filler,
        Self::Highlight,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::Sponsor => "sponsor",
            Self::SelfPromo => "selfpromo",
            Self::Interaction => "interaction",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Preview => "preview",
            Self::MusicOfftopic => "music_offtopic",
            Self::Filler => "filler",
            Self::Highlight => "poi_highlight",
        }
    }
    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == k)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Sponsor => "Sponsor",
            Self::SelfPromo => "Unpaid/self promotion",
            Self::Interaction => "Interaction reminder (subscribe)",
            Self::Intro => "Intermission / intro animation",
            Self::Outro => "Endcards / credits",
            Self::Preview => "Preview / recap",
            Self::MusicOfftopic => "Music: non-music section",
            Self::Filler => "Filler tangent / jokes",
            Self::Highlight => "Highlight",
        }
    }
    pub fn short(self) -> &'static str {
        match self {
            Self::Sponsor => "sponsor",
            Self::SelfPromo => "self-promotion",
            Self::Interaction => "interaction reminder",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Preview => "preview",
            Self::MusicOfftopic => "non-music section",
            Self::Filler => "filler",
            Self::Highlight => "highlight",
        }
    }
    /// SponsorBlock's colors.
    pub fn color(self) -> u32 {
        match self {
            Self::Sponsor => 0x00d400,
            Self::SelfPromo => 0xffff00,
            Self::Interaction => 0xcc00ff,
            Self::Intro => 0x00ffff,
            Self::Outro => 0x0202ed,
            Self::Preview => 0x008fd6,
            Self::MusicOfftopic => 0xff9900,
            Self::Filler => 0x7300ff,
            Self::Highlight => 0xff1684,
        }
    }
    pub fn default_action(self) -> SegAction {
        match self {
            Self::Sponsor | Self::MusicOfftopic => SegAction::Skip,
            Self::Filler => SegAction::Off,
            _ => SegAction::Show,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub category: Category,
    /// "skip", "mute", "poi" or "full"
    pub action: String,
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Segments for a video. Uses the hash-prefix endpoint, so the server never learns which
/// video you are watching.
pub fn segments(id: &str) -> Vec<Segment> {
    let prefix = &sha256_hex(id)[..4];
    let cats: Vec<String> = Category::ALL.iter().map(|c| format!("\"{}\"", c.key())).collect();
    let url = format!(
        "https://sponsor.ajay.app/api/skipSegments/{prefix}?categories={}&actionTypes={}",
        crate::yt::enc(&format!("[{}]", cats.join(","))),
        crate::yt::enc(r#"["skip","mute","poi","full"]"#)
    );
    let Ok(mut r) = agent().get(&url).call() else { return vec![] };
    if r.status() != 200 {
        return vec![];
    }
    let Ok(body) = r.body_mut().read_to_string() else { return vec![] };
    let Ok(v) = serde_json::from_str::<Value>(&body) else { return vec![] };
    let mut out = vec![];
    for entry in v.as_array().into_iter().flatten() {
        if entry.get("videoID").and_then(Value::as_str) != Some(id) {
            continue;
        }
        for seg in entry.get("segments").and_then(Value::as_array).into_iter().flatten() {
            let Some(cat) = seg.get("category").and_then(Value::as_str).and_then(Category::from_key) else { continue };
            let range = seg.get("segment").and_then(Value::as_array);
            let at = |i: usize| range.and_then(|r| r.get(i)).and_then(Value::as_f64).unwrap_or(0.0);
            out.push(Segment {
                start: at(0),
                end: at(1),
                category: cat,
                action: seg.get("actionType").and_then(Value::as_str).unwrap_or("skip").to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

// ------------------------------------------------------------------ DeArrow

#[derive(Clone, Debug, Default)]
pub struct Branding {
    /// crowd-sourced title, if there is one better than the original
    pub title: Option<String>,
    /// time (seconds) of the crowd-sourced thumbnail frame
    pub thumb_time: Option<f64>,
    /// voters said the original thumbnail is fine: keep it
    pub thumb_original: bool,
    /// where in the video (0–1) the frame shown when nobody submitted a thumbnail is
    pub random_time: f64,
    /// the video's length in seconds, if DeArrow knows it
    pub duration: Option<f64>,
}

/// DeArrow's title and thumbnail, asked by hash prefix so the server doesn't learn which video
/// it's for. As the extension does: only the top title and thumbnail count, and only if they
/// aren't voted down (unless locked).
pub fn branding(id: &str) -> Branding {
    let none = Branding { random_time: random_time(id), ..Default::default() };
    let prefix = &sha256_hex(id)[..4];
    let Ok(body) = get_text(&format!("https://sponsor.ajay.app/api/branding/{prefix}?fetchAll=true")) else { return none };
    let Ok(v) = serde_json::from_str::<Value>(&body) else { return none };
    let Some(b) = v.get(id) else { return none };
    let top = |key: &str| {
        b.get(key).and_then(Value::as_array).and_then(|a| a.first()).filter(|x| {
            let votes = x.get("votes").and_then(Value::as_i64).unwrap_or(0);
            votes >= 0 || x.get("locked").and_then(Value::as_bool).unwrap_or(false)
        })
    };
    let original = |x: &Value| x.get("original").and_then(Value::as_bool).unwrap_or(false);
    let title = top("titles").filter(|t| !original(t)).and_then(|t| t.get("title")?.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let thumb = top("thumbnails");
    Branding {
        title,
        thumb_time: thumb.filter(|t| !original(t)).and_then(|t| t.get("timestamp")?.as_f64()),
        thumb_original: thumb.is_some_and(original),
        random_time: b.get("randomTime").and_then(Value::as_f64).unwrap_or(none.random_time),
        duration: b.get("videoDuration").and_then(Value::as_f64).filter(|d| *d > 0.0),
    }
}

/// Where DeArrow takes a video's frame when it has no data for it: the extension seeds the
/// Alea generator (Johannes Baagøe's, MIT) with the video id, so the same frame is asked for,
/// one the thumbnail server has likely made already.
pub fn random_time(id: &str) -> f64 {
    // Baagøe's Mash: the seed string to numbers in [0, 1)
    let mut n: f64 = 4022871197.0; // 0xefc8249d
    let mut mash = |data: &str| {
        for c in data.encode_utf16() {
            n += c as f64;
            let mut h = 0.02519603282416938 * n;
            n = uint32(h);
            h -= n;
            h *= n;
            n = uint32(h);
            h -= n;
            n += h * 4294967296.0;
        }
        uint32(n) * 2.3283064365386963e-10
    };
    let (mut s0, mut s1, mut s2) = (mash(" "), mash(" "), mash(" "));
    for s in [&mut s0, &mut s1, &mut s2] {
        *s -= mash(id);
        if *s < 0.0 {
            *s += 1.0;
        }
    }
    // the generator's first number (c starts at 1)
    let t = 2091639.0 * s0 + 2.3283064365386963e-10;
    let r = t - t.floor();
    // not past 90 % of the video
    if r > 0.9 { r - 0.9 } else { r }
}

/// JavaScript's `x >>> 0`.
fn uint32(x: f64) -> f64 {
    (x.trunc().rem_euclid(4294967296.0)).floor()
}

/// A frame from DeArrow's thumbnail server. It only has frames someone asked for before (it
/// answers 204 otherwise); `random`: the frame for a video without a submitted thumbnail, which
/// the extension marks as such.
pub fn dearrow_thumb_url(id: &str, time: f64, random: bool) -> String {
    let official = if random { "&officialTime=true" } else { "" };
    format!("https://dearrow-thumb.ajay.app/api/v1/getThumbnail?videoID={id}&time={time}{official}")
}

/// One of the three frames YouTube itself takes from every video (at a quarter, half and three
/// quarters), the nearest to `at` (0–1).
pub fn youtube_frame_url(id: &str, at: f64) -> String {
    let n = if at < 0.375 { 1 } else if at < 0.625 { 2 } else { 3 };
    format!("https://i.ytimg.com/vi/{id}/hq{n}.jpg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_counts() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1234), "1.2K");
        assert_eq!(compact(522617), "522K");
        assert_eq!(compact(19531472), "19M");
        assert_eq!(compact(1_000_000), "1M");
    }

    #[test]
    fn dearrow_random_time() {
        // the same numbers as seedrandom's alea(id)() in JavaScript (checked with Node)
        for (id, want) in RANDOM_TIMES {
            assert!((random_time(id) - want).abs() < 1e-12, "{id}: {} != {want}", random_time(id));
        }
    }

    const RANDOM_TIMES: [(&str, f64); 5] = [
        ("eRsGyueVLvQ", 0.5700950168538839),
        ("aqz-KE-bpKQ", 0.07200459996238351),
        ("dQw4w9WgXcQ", 0.5678500605281442),
        ("jNQXAC9IVRw", 0.8537647312041372),
        ("_-zZ09aB3c4", 0.32137410854920745),
    ];

    /// DeArrow's servers answer as the app expects (run with `--ignored`; needs the internet).
    #[test]
    #[ignore]
    fn dearrow_live() {
        // Rick Astley's video has a locked title and thumbnail
        let b = branding("dQw4w9WgXcQ");
        assert!(b.title.is_some() && b.thumb_time.is_some(), "{b:?}");
        let png = crate::yt::get_bytes(&dearrow_thumb_url("dQw4w9WgXcQ", b.thumb_time.unwrap(), false)).unwrap();
        assert!(image::load_from_memory(&png).is_ok());
        assert!(image::load_from_memory(&crate::yt::get_bytes(&youtube_frame_url("dQw4w9WgXcQ", 0.5)).unwrap()).is_ok());
    }
}
