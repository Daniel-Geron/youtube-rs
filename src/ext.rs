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
}

/// DeArrow's title and thumbnail for many videos sharing a hash prefix (one request).
pub fn branding(id: &str) -> Branding {
    let prefix = &sha256_hex(id)[..4];
    let Ok(body) = get_text(&format!("https://sponsor.ajay.app/api/branding/{prefix}")) else { return Branding::default() };
    let Ok(v) = serde_json::from_str::<Value>(&body) else { return Branding::default() };
    let Some(b) = v.get(id) else { return Branding::default() };
    let usable = |x: &&Value| {
        let votes = x.get("votes").and_then(Value::as_i64).unwrap_or(0);
        let locked = x.get("locked").and_then(Value::as_bool).unwrap_or(false);
        votes >= 0 || locked
    };
    let title = b.get("titles").and_then(Value::as_array).and_then(|t| t.iter().find(usable)).and_then(|t| {
        if t.get("original").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        t.get("title").and_then(Value::as_str).map(clean_title)
    });
    let thumb_time = b.get("thumbnails").and_then(Value::as_array).and_then(|t| t.iter().find(usable)).and_then(|t| {
        if t.get("original").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        t.get("timestamp").and_then(Value::as_f64)
    });
    Branding { title, thumb_time }
}

/// DeArrow marks words that must keep their casing with a leading `>`; drop the markers.
fn clean_title(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut prev_space = true;
    for c in t.chars() {
        if c == '>' && prev_space {
            continue;
        }
        prev_space = c.is_whitespace();
        out.push(c);
    }
    out.trim().to_string()
}

pub fn dearrow_thumb_url(id: &str, time: f64) -> String {
    format!("https://dearrow-thumb.ajay.app/api/v1/getThumbnail?videoID={id}&time={time}")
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
    fn dearrow_markers() {
        assert_eq!(clean_title(">iPhone review: the >USB-C one"), "iPhone review: the USB-C one");
        assert_eq!(clean_title("a -> b"), "a -> b");
    }
}
