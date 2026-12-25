//! YouTube's own web API ("InnerTube", the JSON API youtube.com uses); signed in (see `auth`) when you chose to.
//! Responses are deeply nested and change shape often, so items are found by walking the
//! whole tree for the renderers we know instead of following fixed paths.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;

const API: &str = "https://www.youtube.com/youtubei/v1";
const CLIENT_VERSION: &str = "2.20261201.01.00";
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(25)))
            .user_agent(UA)
            .build()
            .into()
    })
}

pub fn get_bytes(url: &str) -> Result<Vec<u8>, String> {
    let mut r = agent().get(url).call().map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    r.body_mut().with_config().limit(20 << 20).read_to_vec().map_err(|e| e.to_string())
}

pub fn get_text(url: &str) -> Result<String, String> {
    let mut r = agent().get(url).call().map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    r.body_mut().with_config().limit(20 << 20).read_to_string().map_err(|e| e.to_string())
}

fn post(endpoint: &str, body: Value) -> Result<Value, String> {
    post_with(endpoint, body, false)
}

/// `main`: as the account's main channel, whichever one you use.
fn post_with(endpoint: &str, body: Value, main: bool) -> Result<Value, String> {
    let account = crate::auth::current();
    let v = post_as(endpoint, body.clone(), account.as_ref(), main)?;
    // signed in, but YouTube answered as if not: the copied cookies went stale, so copy them
    // again from the browser and retry once
    let logged_out = v.pointer("/responseContext/mainAppWebResponseContext/loggedOut").and_then(Value::as_bool) == Some(true);
    if let Some(a) = account.filter(|_| logged_out) {
        if crate::auth::refresh(&a) {
            return post_as(endpoint, body, crate::auth::current().as_ref(), main);
        }
    }
    Ok(v)
}

fn post_as(endpoint: &str, mut body: Value, account: Option<&crate::auth::Account>, main: bool) -> Result<Value, String> {
    body["context"] = json!({
        "client": { "clientName": "WEB", "clientVersion": CLIENT_VERSION, "hl": "en", "gl": "US" }
    });
    let url = format!("{API}/{endpoint}?prettyPrint=false");
    let mut req = agent()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", CLIENT_VERSION)
        .header("Origin", crate::auth::ORIGIN);
    // signed in: your own recommendations, subscriptions and history
    if let Some(a) = account {
        let (cookie, auth) = a.headers();
        req = req.header("Cookie", cookie).header("Authorization", auth).header("X-Origin", crate::auth::ORIGIN).header("X-Goog-AuthUser", "0");
        if !main && !a.page_id.is_empty() {
            req = req.header("X-Goog-PageId", &a.page_id);
        }
    }
    let mut r = req.send(body.to_string()).map_err(|e| format!("Network error: {e}"))?;
    let status = r.status().as_u16();
    let text = r.body_mut().with_config().limit(40 << 20).read_to_string().map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(format!("YouTube returned HTTP {status}"));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ model

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Video {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub channel_id: String,
    /// "12:34", "" when unknown
    #[serde(default)]
    pub duration: String,
    #[serde(default)]
    pub views: String,
    /// "3 days ago"
    #[serde(default)]
    pub published: String,
    /// unix time, when known exactly (subscription feed)
    #[serde(default)]
    pub ts: i64,
    #[serde(default)]
    pub short: bool,
    #[serde(default)]
    pub live: bool,
    /// how much of it you've watched, per YouTube (signed in), 0–100
    #[serde(default, skip_serializing_if = "is_zero")]
    pub progress: u8,
    /// tokens for telling YouTube "Not interested" / "Don't recommend channel" (signed in)
    #[serde(skip)]
    pub feedback: Option<Box<(String, String)>>,
    /// the channel's picture and a bit of the description, as search results give them
    #[serde(skip)]
    pub avatar: String,
    #[serde(skip)]
    pub snippet: String,
    /// play this file instead of the stream (a download)
    #[serde(skip)]
    pub file: Option<std::path::PathBuf>,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

impl Video {
    /// The video in a media file: our downloads (and yt-dlp's) have the video's id in their
    /// name, "Title [id].mp4", so they get its page too; any other file gets an id of its own.
    pub fn from_file(path: &std::path::Path) -> Video {
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let known = name.strip_suffix(']').and_then(|n| n.rsplit_once('[')).filter(|(_, id)| is_video_id(id));
        let (title, id) = match known {
            Some((t, id)) => (t.trim().to_string(), id.to_string()),
            None => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                path.hash(&mut h);
                (name.clone(), format!("local-{:016x}", h.finish()))
            }
        };
        Video { id, title, file: Some(path.to_path_buf()), ..Default::default() }
    }

    /// False for a file that isn't known to be from YouTube: there's nothing to look up.
    pub fn on_youtube(&self) -> bool {
        is_video_id(&self.id)
    }

    pub fn thumb_url(&self) -> String {
        format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", self.id)
    }
    pub fn url(&self) -> String {
        watch_url(&self.id)
    }
    pub fn duration_secs(&self) -> f64 {
        parse_clock(&self.duration).unwrap_or(0.0)
    }
}

pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChannelItem {
    pub id: String,
    pub name: String,
    pub avatar: String,
    pub subs: String,
    pub handle: String,
}

#[derive(Clone, Debug, Default)]
pub struct PlaylistItem {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub thumb: String,
    pub count: String,
    pub mix: bool,
}

#[derive(Clone, Debug)]
pub enum Item {
    Video(Video),
    Channel(ChannelItem),
    Playlist(PlaylistItem),
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
    pub cont: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Watch {
    pub video: Video,
    pub avatar: String,
    pub subs: String,
    pub likes: String,
    pub date: String,
    pub description: String,
    pub related: Page,
    pub comments_cont: Option<String>,
    pub playlist: Option<WatchPlaylist>,
    pub autoplay: Option<String>,
    /// signed in: your rating (Some(true) = liked, Some(false) = disliked)
    pub liked: Option<bool>,
    /// signed in: whether you're subscribed to the channel
    pub subscribed: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct WatchPlaylist {
    pub id: String,
    pub title: String,
    pub videos: Vec<Video>,
}

#[derive(Clone, Debug, Default)]
pub struct Comment {
    pub author: String,
    pub author_id: String,
    pub avatar: String,
    pub text: String,
    pub published: String,
    pub likes: String,
    pub replies: String,
    pub replies_cont: Option<String>,
    pub creator: bool,
    pub hearted: bool,
    pub reply: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Comments {
    pub count: String,
    pub items: Vec<Comment>,
    pub cont: Option<String>,
    /// continuation tokens for the "Top" and "Newest" sort orders
    pub sort_top: Option<String>,
    pub sort_new: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Channel {
    pub info: ChannelItem,
    pub description: String,
    pub videos: Page,
    /// the tab's sort orders ("Latest", "Popular", "Oldest"): label, the token that loads
    /// the videos in that order, and whether it's the one shown
    pub sorts: Vec<(String, String, bool)>,
}

// ------------------------------------------------------------------ JSON helpers

/// Text of a YouTube text object: `simpleText`, `runs[].text` or `content`.
/// An `attributedText` (descriptions) with each link's shortened text ("site.com/pa...")
/// replaced by the full address it opens, so clicking it opens the whole link.
pub fn text_with_links(v: &Value) -> String {
    let Some(content) = v.get("content").and_then(Value::as_str) else { return text(v) };
    let Some(runs) = v.get("commandRuns").and_then(Value::as_array) else { return content.to_string() };
    // the run offsets count UTF-16 units, like JavaScript strings
    let units: Vec<u16> = content.encode_utf16().collect();
    let mut links: Vec<(usize, usize, String)> = runs
        .iter()
        .filter_map(|r| {
            let start = r.get("startIndex")?.as_u64()? as usize;
            let len = r.get("length")?.as_u64()? as usize;
            let url = find(r, "urlEndpoint")
                .and_then(|u| u.get("url"))
                .or_else(|| find(r, "webCommandMetadata").and_then(|m| m.get("url")))?
                .as_str()?;
            Some((start, len, real_url(url)?))
        })
        .filter(|(s, l, _)| s + l <= units.len())
        .collect();
    links.sort_by_key(|l| l.0);
    let mut out = String::new();
    let mut at = 0;
    for (start, len, url) in links {
        if start < at {
            continue;
        }
        out.push_str(&String::from_utf16_lossy(&units[at..start]));
        let shown = String::from_utf16_lossy(&units[start..start + len]);
        // links that show (a shortened form of) an address, and the social-link chips
        // ("  / name  " next to a site icon, "  • Video  " for a video); keep names like "@channel"
        let bare = shown.trim_matches(|c: char| c.is_whitespace());
        if bare.contains('.') && !bare.contains(char::is_whitespace) {
            out.push_str(&url);
        } else if bare.starts_with(['/', '•']) {
            if shown.starts_with(char::is_whitespace) {
                out.push(' ');
            }
            out.push_str(&url);
            if shown.ends_with(char::is_whitespace) {
                out.push(' ');
            }
        } else {
            out.push_str(&shown);
        }
        at = start + len;
    }
    out.push_str(&String::from_utf16_lossy(&units[at..]));
    out
}

/// The address behind a link: YouTube's `/redirect?q=<url>` unwrapped, relative YouTube
/// paths made absolute.
fn real_url(url: &str) -> Option<String> {
    if url.starts_with('/') {
        return Some(format!("https://www.youtube.com{url}"));
    }
    if url.contains("youtube.com/redirect") {
        let q = url.split(['?', '&']).find_map(|kv| kv.strip_prefix("q="))?;
        return Some(percent_decode(q));
    }
    url.starts_with("http").then(|| url.to_string())
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        match b[i] {
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        return runs.iter().filter_map(|r| r.get("text").and_then(Value::as_str)).collect();
    }
    if let Some(s) = v.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    String::new()
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// First value stored under `key` anywhere inside `v` (depth first).
pub fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                return Some(x);
            }
            m.values().find_map(|x| find(x, key))
        }
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn find_all<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == key {
                    out.push(x);
                } else {
                    find_all(x, key, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| find_all(x, key, out)),
        _ => {}
    }
}

fn channel_id_in(v: &Value) -> String {
    let mut all = vec![];
    find_all(v, "browseId", &mut all);
    all.iter().filter_map(|b| b.as_str()).find(|b| b.starts_with("UC")).unwrap_or("").to_string()
}

fn https(u: &str) -> String {
    if let Some(r) = u.strip_prefix("//") { format!("https://{r}") } else { u.to_string() }
}

fn last_thumb(v: Option<&Value>) -> String {
    let Some(v) = v else { return String::new() };
    let list = v.get("thumbnails").or_else(|| v.get("sources")).and_then(Value::as_array);
    list.and_then(|l| l.last()).map(|t| https(&s(t, "url"))).unwrap_or_default()
}

/// "1:02:03" → seconds.
pub fn parse_clock(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() || !s.contains(':') {
        return None;
    }
    let mut total = 0.0;
    for part in s.split(':') {
        total = total * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    Some(total)
}

// ------------------------------------------------------------------ item parsing

/// A real video id: 11 of A-Z a-z 0-9 - _ (promotions use other ids, such as Premium
/// offers that look like videos in the feeds).
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn video_renderer(r: &Value) -> Option<Video> {
    let id = s(r, "videoId");
    if !is_video_id(&id) {
        return None;
    }
    let byline = r.get("ownerText").or_else(|| r.get("longBylineText")).or_else(|| r.get("shortBylineText"));
    let mut duration = r.get("lengthText").map(text).unwrap_or_default();
    let mut live = false;
    if let Some(o) = find(r, "thumbnailOverlayTimeStatusRenderer") {
        if duration.is_empty() {
            duration = o.get("text").map(text).unwrap_or_default();
        }
        live |= s(o, "style") == "LIVE";
    }
    let mut badges = vec![];
    find_all(r, "metadataBadgeRenderer", &mut badges);
    live |= badges.iter().any(|b| s(b, "style") == "BADGE_STYLE_TYPE_LIVE_NOW");
    let views = r.get("shortViewCountText").or_else(|| r.get("viewCountText")).map(text).unwrap_or_default();
    Some(Video {
        id,
        title: r.get("title").map(text).unwrap_or_default(),
        channel: byline.map(text).unwrap_or_default(),
        channel_id: byline.map(channel_id_in).unwrap_or_default(),
        duration: if live { String::new() } else { duration },
        views,
        published: r.get("publishedTimeText").map(text).unwrap_or_default(),
        ts: 0,
        short: false,
        live,
        progress: find(r, "thumbnailOverlayResumePlaybackRenderer").and_then(|o| o.get("percentDurationWatched")).and_then(Value::as_u64).unwrap_or(0).min(100) as u8,
        feedback: None,
        avatar: last_thumb(find(r, "channelThumbnailWithLinkRenderer").and_then(|c| c.get("thumbnail"))),
        snippet: r.pointer("/detailedMetadataSnippets/0/snippetText").or_else(|| r.get("descriptionSnippet")).map(text).unwrap_or_default(),
        file: None,
    })
}

fn lockup(r: &Value) -> Option<Item> {
    let id = s(r, "contentId");
    let kind = s(r, "contentType");
    let meta = r.get("metadata").and_then(|m| m.get("lockupMetadataViewModel"))?;
    let title = meta.get("title").map(text).unwrap_or_default();
    let mut parts: Vec<String> = vec![];
    if let Some(rows) = find(meta, "metadataRows").and_then(Value::as_array) {
        for row in rows {
            if let Some(ps) = row.get("metadataParts").and_then(Value::as_array) {
                for p in ps {
                    let t = p.get("text").map(text).unwrap_or_default();
                    if !t.is_empty() {
                        parts.push(t);
                    }
                }
            }
        }
    }
    let mut badges = vec![];
    if let Some(img) = r.get("contentImage") {
        find_all(img, "thumbnailBadgeViewModel", &mut badges);
    }
    let badge = badges.iter().map(|b| s(b, "text")).find(|t| !t.is_empty()).unwrap_or_default();
    match kind.as_str() {
        "LOCKUP_CONTENT_TYPE_VIDEO" if is_video_id(&id) => {
            let mut v = Video { id, title, channel_id: channel_id_in(meta), feedback: feedback_tokens(meta), ..Default::default() };
            if let Some(img) = r.get("contentImage") {
                v.progress = find(img, "thumbnailOverlayProgressBarViewModel").and_then(|o| o.get("startPercent")).and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
            }
            for p in parts {
                let l = p.to_lowercase();
                if l.contains("view") || l.contains("watching") {
                    v.views = p;
                } else if l.contains("ago") || l.starts_with("streamed") || l.starts_with("premiere") || l.starts_with("scheduled") {
                    v.published = p;
                } else if v.channel.is_empty() && !l.contains("playlist") {
                    v.channel = p;
                }
            }
            if badge.eq_ignore_ascii_case("live") {
                v.live = true;
            } else if parse_clock(&badge).is_some() {
                v.duration = badge;
            } else if badge.to_lowercase() == "short" || badge.to_lowercase() == "shorts" {
                v.short = true;
            }
            Some(Item::Video(v))
        }
        "LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_PODCAST" | "LOCKUP_CONTENT_TYPE_ALBUM" => {
            let thumb = r.get("contentImage").and_then(|c| find(c, "image")).map(|i| last_thumb(Some(i))).unwrap_or_default();
            let channel = parts.iter().find(|p| !p.to_lowercase().contains("view") && !p.contains("ago") && p.as_str() != "Playlist").cloned().unwrap_or_default();
            Some(Item::Playlist(PlaylistItem { mix: id.starts_with("RD"), id, title, channel, thumb, count: badge }))
        }
        _ => None,
    }
}

/// The "Not interested" and "Don't recommend channel" tokens from a video's menu.
fn feedback_tokens(meta: &Value) -> Option<Box<(String, String)>> {
    let mut items = vec![];
    find_all(meta, "listItemViewModel", &mut items);
    let token = |label: &str| {
        items
            .iter()
            .find(|i| i.pointer("/title/content").and_then(Value::as_str) == Some(label))
            .and_then(|i| i.pointer("/rendererContext/commandContext/onTap/innertubeCommand/feedbackEndpoint/feedbackToken"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let t = (token("Not interested"), token("Don't recommend channel"));
    (!t.0.is_empty() || !t.1.is_empty()).then(|| Box::new(t))
}

fn shorts_lockup(r: &Value) -> Option<Video> {
    let id = find(r, "reelWatchEndpoint").map(|e| s(e, "videoId")).filter(|i| !i.is_empty()).or_else(|| {
        s(r, "entityId").strip_prefix("shorts-shelf-item-").map(str::to_string)
    })?;
    let ov = r.get("overlayMetadata");
    Some(Video {
        id,
        title: ov.and_then(|o| o.get("primaryText")).map(text).unwrap_or_default(),
        // (some shelves leave the views out, except in the text for screen readers:
        // "title, 47 thousand views, 14 hours ago - play Short")
        views: ov.and_then(|o| o.get("secondaryText")).map(text).filter(|t| !t.is_empty()).unwrap_or_else(|| {
            let said = s(r, "accessibilityText");
            said.rsplit(", ").map(|p| p.split(" - ").next().unwrap_or(p)).find(|p| p.ends_with(" views")).unwrap_or("").replace(" thousand", "K").replace(" million", "M").replace(" billion", "B")
        }),
        short: true,
        ..Default::default()
    })
}

/// The name of a video's channel, for Shorts: YouTube's lists of those don't say whose they are.
pub fn channel_name(id: &str) -> Option<String> {
    let body = get_text(&format!("https://www.youtube.com/oembed?format=json&url={}", enc(&watch_url(id)))).ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    Some(s(&v, "author_name")).filter(|n| !n.is_empty())
}

fn reel_item(r: &Value) -> Option<Video> {
    let id = s(r, "videoId");
    if id.is_empty() {
        return None;
    }
    Some(Video {
        id,
        title: r.get("headline").map(text).unwrap_or_default(),
        views: r.get("viewCountText").map(text).unwrap_or_default(),
        short: true,
        ..Default::default()
    })
}

fn channel_renderer(r: &Value) -> Option<ChannelItem> {
    let id = s(r, "channelId");
    if id.is_empty() {
        return None;
    }
    // YouTube shows the @handle in `subscriberCountText` and the subscriber count in
    // `videoCountText` for channels that have a handle.
    let a = r.get("subscriberCountText").map(text).unwrap_or_default();
    let b = r.get("videoCountText").map(text).unwrap_or_default();
    let (handle, subs) = if a.starts_with('@') { (a, b) } else { (String::new(), a) };
    Some(ChannelItem { id, name: r.get("title").map(text).unwrap_or_default(), avatar: last_thumb(r.get("thumbnail")), subs, handle })
}

fn playlist_renderer(r: &Value, mix: bool) -> Option<PlaylistItem> {
    let id = s(r, "playlistId");
    if id.is_empty() {
        return None;
    }
    let thumb = r
        .get("thumbnails")
        .and_then(|t| t.get(0))
        .map(|t| last_thumb(Some(t)))
        .or_else(|| r.get("thumbnail").map(|t| last_thumb(Some(t))))
        .unwrap_or_default();
    Some(PlaylistItem {
        id,
        title: r.get("title").map(text).unwrap_or_default(),
        channel: r.get("longBylineText").or_else(|| r.get("shortBylineText")).map(text).unwrap_or_default(),
        thumb,
        count: r.get("videoCountText").or_else(|| r.get("videoCountShortText")).map(text).unwrap_or_else(|| s(r, "videoCount")),
        mix,
    })
}

/// Collects every video / channel / playlist and the continuation token found under `v`.
pub fn collect(v: &Value, page: &mut Page) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match k.as_str() {
                    "videoRenderer" | "compactVideoRenderer" | "gridVideoRenderer" | "playlistVideoRenderer" | "playlistPanelVideoRenderer" => {
                        if let Some(v) = video_renderer(x) {
                            page.items.push(Item::Video(v));
                        }
                    }
                    "lockupViewModel" => {
                        if let Some(i) = lockup(x) {
                            page.items.push(i);
                        }
                    }
                    "shortsLockupViewModel" => {
                        if let Some(v) = shorts_lockup(x) {
                            page.items.push(Item::Video(v));
                        }
                    }
                    "reelItemRenderer" => {
                        if let Some(v) = reel_item(x) {
                            page.items.push(Item::Video(v));
                        }
                    }
                    "channelRenderer" | "gridChannelRenderer" => {
                        if let Some(c) = channel_renderer(x) {
                            page.items.push(Item::Channel(c));
                        }
                    }
                    "playlistRenderer" | "gridPlaylistRenderer" => {
                        if let Some(p) = playlist_renderer(x, false) {
                            page.items.push(Item::Playlist(p));
                        }
                    }
                    "radioRenderer" | "compactRadioRenderer" => {
                        if let Some(p) = playlist_renderer(x, true) {
                            page.items.push(Item::Playlist(p));
                        }
                    }
                    // (the newer name: playlists past their first 100 videos)
                    "continuationItemRenderer" | "continuationItemViewModel" => {
                        if let Some(t) = find(x, "token").and_then(Value::as_str) {
                            page.cont = Some(t.to_string());
                        }
                    }
                    // ads and promotions: never shown
                    "adSlotRenderer" | "promotedSparklesWebRenderer" | "searchPyvRenderer" | "promotedVideoRenderer"
                    | "movieOfferModuleRenderer" | "brandVideoShelfRenderer" | "brandVideoSingletonRenderer" | "statementBannerRenderer" => {}
                    // the watch page's "chips" and menus contain no items we want
                    "menu" | "menuRenderer" | "frameworkUpdates" | "header" | "topbar" => {}
                    _ => collect(x, page),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, page)),
        _ => {}
    }
}

fn dedupe(page: &mut Page) {
    let mut seen = std::collections::HashSet::new();
    page.items.retain(|i| {
        let key = match i {
            Item::Video(v) => format!("v{}", v.id),
            Item::Channel(c) => format!("c{}", c.id),
            Item::Playlist(p) => format!("p{}", p.id),
        };
        seen.insert(key)
    });
}

// ------------------------------------------------------------------ endpoints

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SearchFilter {
    #[default]
    All,
    Videos,
    Channels,
    Playlists,
    Recent,
}

impl SearchFilter {
    pub const ALL: [SearchFilter; 5] = [Self::All, Self::Videos, Self::Channels, Self::Playlists, Self::Recent];
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Videos => "Videos",
            Self::Channels => "Channels",
            Self::Playlists => "Playlists",
            Self::Recent => "Newest",
        }
    }
    fn params(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Videos => Some("EgIQAQ%3D%3D"),
            Self::Channels => Some("EgIQAg%3D%3D"),
            Self::Playlists => Some("EgIQAw%3D%3D"),
            Self::Recent => Some("CAISAhAB"),
        }
    }
}

pub fn search(query: &str, filter: SearchFilter) -> Result<Page, String> {
    let mut body = json!({ "query": query });
    if let Some(p) = filter.params() {
        body["params"] = json!(p.replace("%3D", "="));
    }
    let v = post("search", body)?;
    let mut page = Page::default();
    collect(v.get("contents").unwrap_or(&v), &mut page);
    dedupe(&mut page);
    Ok(page)
}

/// Next page of a search, channel, playlist or related list.
pub fn more(endpoint: &str, token: &str) -> Result<Page, String> {
    let v = post(endpoint, json!({ "continuation": token }))?;
    let mut page = Page::default();
    let root = v.get("onResponseReceivedCommands").or_else(|| v.get("onResponseReceivedActions")).or_else(|| v.get("onResponseReceivedEndpoints")).unwrap_or(&v);
    collect(root, &mut page);
    dedupe(&mut page);
    Ok(page)
}

pub fn suggestions(query: &str) -> Vec<String> {
    let url = format!("https://suggestqueries-clients6.youtube.com/complete/search?client=youtube&ds=yt&hl=en&q={}", enc(query));
    let Ok(body) = get_text(&url) else { return vec![] };
    let Some(start) = body.find('(') else { return vec![] };
    let json = body[start + 1..].trim_end().trim_end_matches(')');
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    v.get(1)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.get(0).and_then(Value::as_str).map(str::to_string)).take(10).collect())
        .unwrap_or_default()
}

pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn watch(id: &str, playlist: Option<&str>) -> Result<Watch, String> {
    let mut body = json!({ "videoId": id });
    if let Some(p) = playlist {
        body["playlistId"] = json!(p);
    }
    let v = post("next", body)?;
    let results = v.pointer("/contents/twoColumnWatchNextResults").ok_or("This video isn't available.")?;
    let primary = find(results, "videoPrimaryInfoRenderer").cloned().unwrap_or(Value::Null);
    let secondary = find(results, "videoSecondaryInfoRenderer").cloned().unwrap_or(Value::Null);
    let owner = secondary.pointer("/owner/videoOwnerRenderer").cloned().unwrap_or(Value::Null);
    let mut w = Watch::default();
    w.video.id = id.to_string();
    w.video.title = primary.get("title").map(text).unwrap_or_default();
    w.video.channel = owner.get("title").map(text).unwrap_or_default();
    w.video.channel_id = owner.get("title").map(channel_id_in).unwrap_or_default();
    if w.video.channel_id.is_empty() {
        w.video.channel_id = channel_id_in(&owner);
    }
    w.avatar = last_thumb(owner.get("thumbnail")).replace("=s176", "=s88");
    w.subs = owner.get("subscriberCountText").map(text).unwrap_or_default();
    if let Some(vc) = find(&primary, "videoViewCountRenderer") {
        w.video.views = vc.get("viewCount").map(text).unwrap_or_default();
        w.video.live = vc.get("isLive").and_then(Value::as_bool).unwrap_or(false);
    }
    w.date = primary.get("dateText").map(text).unwrap_or_default();
    w.video.published = primary.get("relativeDateText").map(text).unwrap_or_default();
    w.likes = find(&primary, "likeButtonViewModel").and_then(|l| find(l, "buttonViewModel")).map(|b| s(b, "title")).unwrap_or_default();
    w.description = secondary.get("attributedDescription").map(text_with_links).unwrap_or_default();

    // comments: the continuation inside the "comment-item-section"
    let mut sections = vec![];
    find_all(results, "itemSectionRenderer", &mut sections);
    for sec in sections {
        if s(sec, "sectionIdentifier") == "comment-item-section" {
            w.comments_cont = find(sec, "token").and_then(Value::as_str).map(str::to_string);
        }
    }
    if let Some(sec) = results.get("secondaryResults") {
        collect(sec, &mut w.related);
        dedupe(&mut w.related);
    }
    // testing only: YT_TEST_RELATED=query shows that search's results as the related videos
    if let Ok(q) = std::env::var("YT_TEST_RELATED") {
        w.related = search(&q, SearchFilter::All)?;
        w.related.cont = None;
    }
    // signed in: your like and subscription (kept in "entities" next to the page)
    let mut statuses = vec![];
    find_all(&primary, "likeStatusEntity", &mut statuses);
    for st in statuses {
        match s(st, "likeStatus").as_str() {
            "LIKE" => w.liked = Some(true),
            "DISLIKE" => w.liked = Some(false),
            _ => {}
        }
    }
    let mut subs = vec![];
    find_all(&v, "subscriptionStateEntity", &mut subs);
    if let Some(sub) = subs.first() {
        w.subscribed = sub.get("subscribed").and_then(Value::as_bool);
    }
    // YouTube's own pick for what plays next (personal when signed in)
    if let Some(id) = results.pointer("/autoplay/autoplay/sets/0/autoplayVideo/watchEndpoint/videoId").and_then(Value::as_str) {
        w.autoplay = Some(id.to_string());
    }
    if let Some(pl) = results.pointer("/playlist/playlist") {
        let mut page = Page::default();
        collect(pl.get("contents").unwrap_or(&Value::Null), &mut page);
        w.playlist = Some(WatchPlaylist {
            id: s(pl, "playlistId"),
            title: pl.get("title").map(text).unwrap_or_default(),
            videos: page.items.into_iter().filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None }).collect(),
        });
    }
    Ok(w)
}

/// Chapters from timestamps in a description ("0:00 Intro" lines), YouTube's rule: the
/// first at 0:00, at least three, in order.
pub fn description_chapters(desc: &str) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = vec![];
    for line in desc.lines() {
        let line = line.trim();
        let Some((i, t)) = line.split_whitespace().enumerate().take(2).find_map(|(i, w)| parse_clock(w.trim_matches(|c: char| "()[]".contains(c))).map(|t| (i, t))) else {
            continue;
        };
        let words: Vec<&str> = line.split_whitespace().collect();
        let title = words.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, w)| *w).collect::<Vec<_>>().join(" ");
        let title = title.trim_matches(|c: char| c == '-' || c == '–' || c == '—' || c == '|' || c == ':' || c.is_whitespace()).to_string();
        if out.last().map(|(p, _)| t > *p).unwrap_or(t == 0.0) {
            out.push((t, title));
        }
    }
    if out.len() >= 3 { out } else { vec![] }
}

/// Your personal home feed (signed in) — the same recommendations youtube.com shows you.
pub fn home() -> Result<Page, String> {
    browse_feed("FEwhat_to_watch")
}

/// The videos YouTube suggests next to a video. (Its next page isn't a feed's: no token.)
pub fn related(id: &str) -> Result<Page, String> {
    let mut page = watch(id, None)?.related;
    page.cont = None;
    dedupe(&mut page);
    Ok(page)
}

/// Latest videos from your subscriptions, as YouTube lists them (signed in).
pub fn subscriptions_feed() -> Result<Page, String> {
    browse_feed("FEsubscriptions")
}

/// Your watch history on YouTube, newest first (signed in).
pub fn history_feed() -> Result<Page, String> {
    browse_feed("FEhistory")
}

/// Your playlists, including saved ones, Liked videos and Watch later (signed in).
pub fn my_playlists() -> Result<Page, String> {
    browse_feed("FEplaylist_aggregation")
}

/// Sends a "Not interested" / "Don't recommend channel" token to YouTube.
pub fn feedback(token: &str) -> Result<(), String> {
    let v = post("feedback", json!({ "feedbackTokens": [token] }))?;
    if v.pointer("/feedbackResponses/0/isProcessed").and_then(Value::as_bool) == Some(false) {
        return Err("YouTube didn't accept that".into());
    }
    Ok(())
}

fn browse_feed(id: &str) -> Result<Page, String> {
    let v = post("browse", json!({ "browseId": id }))?;
    let mut page = Page::default();
    collect(v.get("contents").unwrap_or(&v), &mut page);
    dedupe(&mut page);
    if page.items.is_empty() {
        return Err("YouTube returned an empty feed. Your sign-in may have expired: sign in again in Settings.".into());
    }
    Ok(page)
}

// ------------------------------------------------------------------ your account (signed in)

/// Your name, handle and picture.
#[derive(Clone, Debug, Default)]
pub struct Me {
    pub name: String,
    pub handle: String,
    pub avatar: String,
    /// which of the account's channels it is (see `auth::Account`); empty for the main one
    pub page_id: String,
}

/// The channels of your account: the main one and any brand channels.
pub fn identities() -> Result<Vec<Me>, String> {
    let body = json!({ "requestType": "ACCOUNTS_LIST_REQUEST_TYPE_CHANNEL_SWITCHER", "callCircumstance": "SWITCHING_USERS_FULL" });
    Ok(identities_in(&post_with("account/accounts_list", body, true)?))
}

fn identities_in(v: &Value) -> Vec<Me> {
    let mut items = vec![];
    find_all(v, "accountItem", &mut items);
    find_all(v, "accountItemRenderer", &mut items);
    let mut out: Vec<Me> = vec![];
    for i in items {
        // channels of another Google account in the same browser: these requests can't use them
        let other = find(i, "signinUrl").and_then(Value::as_str).and_then(|u| u.split(['?', '&']).find_map(|kv| kv.strip_prefix("authuser="))).is_some_and(|n| n != "0");
        if other || i.get("isDisabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let page_id = find(i, "pageIdToken").map(|t| s(t, "pageId")).unwrap_or_default();
        if (!page_id.is_empty() && !crate::auth::is_page_id(&page_id)) || out.iter().any(|o| o.page_id == page_id) {
            continue;
        }
        out.push(Me {
            name: i.get("accountName").map(text).unwrap_or_default(),
            handle: i.get("channelHandle").map(text).unwrap_or_default(),
            avatar: last_thumb(i.get("accountPhoto")),
            page_id,
        });
    }
    out
}

pub fn me() -> Result<Me, String> {
    let v = post("account/account_menu", json!({}))?;
    let header = find(&v, "activeAccountHeaderRenderer").ok_or("not signed in")?;
    Ok(Me {
        name: header.get("accountName").map(text).unwrap_or_default(),
        handle: header.get("channelHandle").map(text).unwrap_or_default(),
        avatar: last_thumb(header.get("accountPhoto")),
        page_id: crate::auth::page_id(),
    })
}

/// The channels you're subscribed to (all pages).
pub fn my_channels() -> Result<Vec<ChannelItem>, String> {
    let mut v = post("browse", json!({ "browseId": "FEchannels" }))?;
    let mut out: Vec<ChannelItem> = vec![];
    for _ in 0..40 {
        let mut page = Page::default();
        let root = v.get("onResponseReceivedActions").or_else(|| v.get("contents")).unwrap_or(&v);
        collect(root, &mut page);
        for i in page.items {
            if let Item::Channel(c) = i {
                if !out.iter().any(|o| o.id == c.id) {
                    out.push(c);
                }
            }
        }
        let Some(token) = page.cont else { break };
        v = post("browse", json!({ "continuation": token }))?;
    }
    if out.is_empty() {
        return Err("No subscriptions found on your account.".into());
    }
    Ok(out)
}

/// Like (`Some(true)`), dislike (`Some(false)`) or clear your rating of a video.
pub fn rate(id: &str, rating: Option<bool>) -> Result<(), String> {
    let endpoint = match rating {
        Some(true) => "like/like",
        Some(false) => "like/dislike",
        None => "like/removelike",
    };
    post(endpoint, json!({ "target": { "videoId": id } })).map(|_| ())
}

pub fn subscribe(channel_id: &str, on: bool) -> Result<(), String> {
    let endpoint = if on { "subscription/subscribe" } else { "subscription/unsubscribe" };
    post(endpoint, json!({ "channelIds": [channel_id] })).map(|_| ())
}

/// Adds a video to (or removes it from) your Watch later playlist.
pub fn watch_later(id: &str, add: bool) -> Result<(), String> {
    let action = if add { json!({ "addedVideoId": id, "action": "ACTION_ADD_VIDEO" }) } else { json!({ "removedVideoId": id, "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID" }) };
    let v = post("browse/edit_playlist", json!({ "playlistId": "WL", "actions": [action] }))?;
    if v.get("status").and_then(Value::as_str).unwrap_or("STATUS_SUCCEEDED") == "STATUS_SUCCEEDED" { Ok(()) } else { Err("YouTube didn't accept the change".into()) }
}

/// Watch-history tracking for a video (signed in): the URLs youtube.com pings so the video
/// shows up in your YouTube history and shapes your recommendations.
#[derive(Clone, Debug)]
pub struct Tracking {
    playback: String,
    watchtime: String,
    cpn: String,
}

pub fn tracking(id: &str) -> Option<Tracking> {
    let v = post("player", json!({ "videoId": id })).ok()?;
    let g = |k: &str| v.pointer(&format!("/playbackTracking/{k}/baseUrl")).and_then(Value::as_str).map(str::to_string);
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) ^ 0x9E37_79B9_7F4A_7C15;
    let cpn = (0..16)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            CHARS[(seed & 63) as usize] as char
        })
        .collect();
    Some(Tracking { playback: g("videostatsPlaybackUrl")?, watchtime: g("videostatsWatchtimeUrl")?, cpn })
}

/// True for https URLs on youtube.com (or a subdomain): the only place cookies may go.
pub fn is_youtube_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    // no user info or port tricks ("youtube.com@evil.example", "evil.example\\.youtube.com")
    if host.contains(['@', '\\', ':']) {
        return false;
    }
    let host = host.to_ascii_lowercase();
    host == "youtube.com" || host.ends_with(".youtube.com")
}

fn ping(url: &str) {
    if !is_youtube_url(url) {
        return;
    }
    let Some(a) = crate::auth::current() else { return };
    let (cookie, auth) = a.headers();
    let mut req = agent().get(url).header("Cookie", cookie).header("Authorization", auth).header("X-Origin", crate::auth::ORIGIN);
    if !a.page_id.is_empty() {
        req = req.header("X-Goog-AuthUser", "0").header("X-Goog-PageId", &a.page_id);
    }
    let _ = req.call();
}

impl Tracking {
    /// "Started watching": adds the video to your YouTube history.
    pub fn started(&self) {
        ping(&format!("{}&ver=2&cpn={}", self.playback, self.cpn));
    }
    /// How much of it you watched (counts toward "watched" in recommendations).
    pub fn watched(&self, upto: f64) {
        ping(&format!("{}&ver=2&cpn={}&st=0&et={:.1}&cmt={:.1}", self.watchtime, self.cpn, upto, upto));
    }
}

/// A page of comments (or of replies, for a reply token).
pub fn comments(token: &str) -> Result<Comments, String> {
    let v = post("next", json!({ "continuation": token }))?;
    let mut out = Comments::default();
    // entity payloads hold the actual comment data, keyed by entity key
    let mut payloads = std::collections::HashMap::new();
    if let Some(muts) = v.pointer("/frameworkUpdates/entityBatchUpdate/mutations").and_then(Value::as_array) {
        for m in muts {
            if let Some(p) = m.pointer("/payload/commentEntityPayload") {
                payloads.insert(s(m, "entityKey"), p.clone());
            }
        }
    }
    if let Some(h) = find(&v, "commentsHeaderRenderer") {
        out.count = h.get("countText").map(text).unwrap_or_default();
        if let Some(items) = find(h, "subMenuItems").and_then(Value::as_array) {
            let tok = |i: usize| items.get(i).and_then(|x| find(x, "token")).and_then(Value::as_str).map(str::to_string);
            out.sort_top = tok(0);
            out.sort_new = tok(1);
        }
    }
    let root = v.get("onResponseReceivedEndpoints").unwrap_or(&v);
    walk_comments(root, &payloads, &mut out);
    Ok(out)
}

fn walk_comments(v: &Value, payloads: &std::collections::HashMap<String, Value>, out: &mut Comments) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match k.as_str() {
                    "commentThreadRenderer" => {
                        let key = find(x, "commentKey").and_then(Value::as_str).unwrap_or("");
                        if let Some(p) = payloads.get(key) {
                            let mut c = parse_comment(p);
                            c.replies_cont = x.get("replies").and_then(|r| find(r, "token")).and_then(Value::as_str).map(str::to_string);
                            out.items.push(c);
                        }
                    }
                    "commentViewModel" => {
                        // a reply (outside a thread)
                        let key = find(x, "commentKey").and_then(Value::as_str).unwrap_or("");
                        if let Some(p) = payloads.get(key) {
                            out.items.push(parse_comment(p));
                        }
                    }
                    "continuationItemRenderer" | "continuationItemViewModel" => {
                        if let Some(t) = find(x, "token").and_then(Value::as_str) {
                            out.cont = Some(t.to_string());
                        }
                    }
                    "commentsHeaderRenderer" => {}
                    _ => walk_comments(x, payloads, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk_comments(x, payloads, out)),
        _ => {}
    }
}

fn parse_comment(p: &Value) -> Comment {
    let props = p.get("properties").cloned().unwrap_or(Value::Null);
    let author = p.get("author").cloned().unwrap_or(Value::Null);
    let toolbar = p.get("toolbar").cloned().unwrap_or(Value::Null);
    let likes = s(&toolbar, "likeCountNotliked");
    Comment {
        author: s(&author, "displayName"),
        author_id: s(&author, "channelId"),
        avatar: s(&author, "avatarThumbnailUrl"),
        text: props.get("content").map(text).unwrap_or_default(),
        published: s(&props, "publishedTime"),
        likes: likes.trim().to_string(),
        replies: s(&toolbar, "replyCount"),
        replies_cont: None,
        creator: author.get("isCreator").and_then(Value::as_bool).unwrap_or(false),
        hearted: toolbar.get("heartActiveTooltip").map(|h| !h.is_null()).unwrap_or(false) && toolbar.get("creatorThumbnailUrl").is_some(),
        reply: props.get("replyLevel").and_then(Value::as_i64).unwrap_or(0) > 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChannelTab {
    #[default]
    Videos,
    Shorts,
    Live,
    Playlists,
}

impl ChannelTab {
    pub const ALL: [ChannelTab; 4] = [Self::Videos, Self::Shorts, Self::Live, Self::Playlists];
    pub fn label(self) -> &'static str {
        match self {
            Self::Videos => "Videos",
            Self::Shorts => "Shorts",
            Self::Live => "Live",
            Self::Playlists => "Playlists",
        }
    }
    fn params(self) -> &'static str {
        match self {
            Self::Videos => "EgZ2aWRlb3PyBgQKAjoA",
            Self::Shorts => "EgZzaG9ydHPyBgUKA5oBAA==",
            Self::Live => "EgdzdHJlYW1z8gYECgJ6AA==",
            Self::Playlists => "EglwbGF5bGlzdHPyBgQKAkIA",
        }
    }
}

pub fn channel(id: &str, tab: ChannelTab) -> Result<Channel, String> {
    let v = post("browse", json!({ "browseId": id, "params": tab.params() }))?;
    let mut ch = Channel::default();
    ch.info.id = id.to_string();
    if let Some(m) = v.pointer("/metadata/channelMetadataRenderer") {
        ch.info.name = s(m, "title");
        ch.info.avatar = last_thumb(m.get("avatar"));
        ch.description = s(m, "description");
        let url = s(m, "vanityChannelUrl");
        if let Some(h) = url.rsplit('/').next().filter(|h| h.starts_with('@')) {
            ch.info.handle = h.to_string();
        }
    }
    if let Some(h) = v.get("header") {
        // "8.82M subscribers", "252 videos" are metadata parts of the page header (the header's
        // own "content" key wraps everything, so search the parts, not "content")
        let mut parts = vec![];
        find_all(h, "metadataParts", &mut parts);
        let texts: Vec<String> = parts.iter().filter_map(|v| v.as_array()).flatten().filter_map(|p| p.pointer("/text/content").and_then(Value::as_str)).map(str::to_string).collect();
        let counts: Vec<&String> = texts.iter().filter(|t| t.contains("subscriber") || t.ends_with(" videos") || t.ends_with(" video")).collect();
        if !counts.is_empty() {
            ch.info.subs = counts.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" • ");
        }
        if ch.info.avatar.is_empty() {
            ch.info.avatar = find(h, "avatarViewModel").map(|a| last_thumb(a.get("image"))).unwrap_or_default();
        }
    }
    ch.info.avatar = ch.info.avatar.replace("=s900", "=s176");
    // only the selected tab's content
    let tabs = v.pointer("/contents/twoColumnBrowseResultsRenderer/tabs").and_then(Value::as_array);
    let selected = tabs.and_then(|t| t.iter().find(|t| find(t, "selected").and_then(Value::as_bool) == Some(true)));
    if let Some(t) = selected.or_else(|| tabs.and_then(|t| t.first())) {
        collect(t, &mut ch.videos);
        let mut chips = vec![];
        find_all(t, "chipViewModel", &mut chips);
        ch.sorts = chips
            .iter()
            .filter_map(|c| {
                let token = c.pointer("/tapCommand/innertubeCommand/continuationCommand/token").and_then(Value::as_str)?;
                Some((s(c, "text"), token.to_string(), c.get("selected").and_then(Value::as_bool) == Some(true)))
            })
            .filter(|(label, _, _)| !label.is_empty())
            .collect();
    }
    if tab == ChannelTab::Shorts {
        for i in &mut ch.videos.items {
            if let Item::Video(v) = i {
                v.short = true;
            }
        }
    }
    for i in &mut ch.videos.items {
        if let Item::Video(v) = i {
            if v.channel.is_empty() {
                v.channel = ch.info.name.clone();
            }
            if v.channel_id.is_empty() {
                v.channel_id = id.to_string();
            }
        }
    }
    dedupe(&mut ch.videos);
    Ok(ch)
}

pub struct Playlist {
    pub title: String,
    pub channel: String,
    pub description: String,
    pub page: Page,
}

pub fn playlist(id: &str) -> Result<Playlist, String> {
    let v = post("browse", json!({ "browseId": format!("VL{id}") }))?;
    let mut page = Page::default();
    collect(v.get("contents").unwrap_or(&v), &mut page);
    dedupe(&mut page);
    let title = v.pointer("/metadata/playlistMetadataRenderer/title").and_then(Value::as_str).unwrap_or("Playlist").to_string();
    let channel = v.get("header").and_then(|h| find(h, "ownerText").or_else(|| find(h, "ownerName"))).map(text).unwrap_or_default();
    // (newer page headers don't say whose it is: when every video is from one channel, that's it)
    let mut channel = channel;
    if channel.is_empty() {
        let mut chans = page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.channel.as_str()) } else { None });
        if let Some(first) = chans.next().filter(|c| !c.is_empty()) {
            if chans.all(|c| c == first) {
                channel = first.to_string();
            }
        }
    }
    let description = v.pointer("/metadata/playlistMetadataRenderer/description").and_then(Value::as_str).unwrap_or("").trim().to_string();
    Ok(Playlist { title, channel, description, page })
}

/// Channel ID for a `@handle`, `/c/name` or `/user/name` URL.
pub fn resolve_channel(url: &str) -> Result<String, String> {
    let v = post("navigation/resolve_url", json!({ "url": url }))?;
    v.pointer("/endpoint/browseEndpoint/browseId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "Channel not found.".into())
}

/// What a pasted link points to.
#[derive(Debug, PartialEq)]
pub enum Link {
    Video { id: String, t: f64, list: Option<String> },
    Channel(String),
    ChannelUrl(String),
    Playlist(String),
}

pub fn parse_link(input: &str) -> Option<Link> {
    let s = input.trim();
    let is_id = is_video_id;
    let lower = s.to_lowercase();
    if !(lower.contains("youtube.com") || lower.contains("youtu.be")) {
        return None;
    }
    let url = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let (host_path, query) = url.split_once('?').unwrap_or((url, ""));
    let path = host_path.split_once('/').map(|(_, p)| p).unwrap_or("");
    let q = |key: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}="))).map(|v| v.split('#').next().unwrap_or("").to_string());
    let t = q("t").map(|t| t.trim_end_matches('s').parse::<f64>().unwrap_or(0.0)).unwrap_or(0.0);
    if host_path.to_lowercase().starts_with("youtu.be") {
        let id: String = path.chars().take(11).collect();
        return is_id(&id).then(|| Link::Video { id, t, list: q("list") });
    }
    let mut segs = path.split('/');
    match segs.next().unwrap_or("") {
        "watch" => q("v").filter(|v| is_id(v)).map(|id| Link::Video { id, t, list: q("list") }),
        "shorts" | "live" | "embed" | "v" => segs.next().map(|x| x.chars().take(11).collect::<String>()).filter(|x| is_id(x)).map(|id| Link::Video { id, t, list: None }),
        "playlist" => q("list").map(Link::Playlist),
        "channel" => segs.next().filter(|c| c.starts_with("UC")).map(|c| Link::Channel(c.to_string())),
        p if p.starts_with('@') || p == "c" || p == "user" => Some(Link::ChannelUrl(format!("https://www.youtube.com/{}", path))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_know_their_video() {
        let v = |p: &str| Video::from_file(std::path::Path::new(p));
        let a = v(r"C:\d\Me at the zoo [4K] [jNQXAC9IVRw].mp4");
        assert_eq!((a.id.as_str(), a.title.as_str()), ("jNQXAC9IVRw", "Me at the zoo [4K]"));
        let b = v(r"C:\d\holiday [2024].mp4");
        assert_eq!(b.title, "holiday [2024]");
        assert!(a.on_youtube() && !b.on_youtube());
        assert_ne!(b.id, v(r"C:\e\holiday [2024].mp4").id);
    }

    #[test]
    fn cookies_only_for_youtube() {
        assert!(is_youtube_url("https://s.youtube.com/api/stats/playback?a=1"));
        assert!(is_youtube_url("https://www.youtube.com"));
        assert!(!is_youtube_url("http://s.youtube.com/api"));
        assert!(!is_youtube_url("https://youtube.com.evil.example/x"));
        assert!(!is_youtube_url("https://evilyoutube.com/x"));
        assert!(!is_youtube_url("https://www.youtube.com@evil.example/x"));
        assert!(!is_youtube_url("https://www.youtube.com:443@evil.example/x"));
        assert!(!is_youtube_url("https://evil.example\\.youtube.com/x"));
    }

    #[test]
    fn shorts_say_their_views() {
        let short = |overlay: Value| {
            let r = json!({ "entityId": "shorts-shelf-item-abcdefghijk", "overlayMetadata": overlay, "accessibilityText": "Cats, dogs, 47 thousand views, 14 hours ago - play Short" });
            shorts_lockup(&r).unwrap()
        };
        assert_eq!(short(json!({ "primaryText": { "content": "Cats, dogs" } })).views, "47K views");
        assert_eq!(short(json!({ "secondaryText": { "content": "47K views" } })).views, "47K views");
    }

    #[test]
    fn video_ids() {
        assert!(is_video_id("aqz-KE-bpKQ"));
        assert!(!is_video_id("sb-acq-c-projectemu-wn-NNDa"));
        assert!(!is_video_id("--exec=calc"));
        assert!(!is_video_id("abc def ghi"));
    }

    #[test]
    fn description_links_are_full() {
        let v: Value = serde_json::from_str(
            r#"{"content":"More info: studio.blender.org/projects/b... and @Blender","commandRuns":[
            {"startIndex":11,"length":32,"onTap":{"innertubeCommand":{"urlEndpoint":{"url":"https://www.youtube.com/redirect?event=video_description&q=https%3A%2F%2Fstudio.blender.org%2Fprojects%2Fbig-buck-bunny%2F&v=x"}}}},
            {"startIndex":48,"length":8,"onTap":{"innertubeCommand":{"browseEndpoint":{"browseId":"UC"}}}}]}"#,
        )
        .unwrap();
        assert_eq!(text_with_links(&v), "More info: https://studio.blender.org/projects/big-buck-bunny/ and @Blender");
        assert_eq!(percent_decode("a%20b%E2%9C%93+c%zz"), "a b✓ c%zz");
        let chips: Value = serde_json::from_str(
            r#"{"content":"I stream!\u00a0\u00a0/\u00a0simpleflips\u00a0\u00a0\nVods:\u00a0\u00a0/\u00a0simpleclips\u00a0\u00a0","commandRuns":[
            {"startIndex":9,"length":17,"onTap":{"innertubeCommand":{"commandMetadata":{"webCommandMetadata":{"url":"https://www.youtube.com/redirect?q=http%3A%2F%2Ftwitch.tv%2Fsimpleflips&v=x"}}}}},
            {"startIndex":32,"length":17,"onTap":{"innertubeCommand":{"urlEndpoint":{"url":"https://www.youtube.com/simpleclips"}}}}]}"#,
        )
        .unwrap();
        assert_eq!(text_with_links(&chips), "I stream! http://twitch.tv/simpleflips \nVods: https://www.youtube.com/simpleclips ");
    }

    #[test]
    fn chapters_from_description() {
        let d = "Intro text
0:00 Intro
1:30 - Part one
(12:05) Part two
not 3:00 a chapter
1:02:03 End";
        let c = description_chapters(d);
        assert_eq!(c, vec![(0.0, "Intro".into()), (90.0, "Part one".into()), (725.0, "Part two".into()), (3723.0, "End".into())]);
        assert!(description_chapters("0:00 a
1:00 b").is_empty());
    }

    #[test]
    fn links() {
        assert_eq!(parse_link("https://youtu.be/dQw4w9WgXcQ?t=42"), Some(Link::Video { id: "dQw4w9WgXcQ".into(), t: 42.0, list: None }));
        assert_eq!(
            parse_link("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123"),
            Some(Link::Video { id: "dQw4w9WgXcQ".into(), t: 0.0, list: Some("PL123".into()) })
        );
        assert_eq!(parse_link("youtube.com/shorts/abcdefghijk"), Some(Link::Video { id: "abcdefghijk".into(), t: 0.0, list: None }));
        assert_eq!(parse_link("https://www.youtube.com/@LinusTechTips"), Some(Link::ChannelUrl("https://www.youtube.com/@LinusTechTips".into())));
        assert_eq!(parse_link("https://www.youtube.com/channel/UCabc"), Some(Link::Channel("UCabc".into())));
        assert_eq!(parse_link("rust tutorial"), None);
    }

    #[test]
    fn clock() {
        assert_eq!(parse_clock("1:02:03"), Some(3723.0));
        assert_eq!(parse_clock("4:13"), Some(253.0));
        assert_eq!(parse_clock("LIVE"), None);
    }

    #[test]
    fn lists_account_channels() {
        let item = |name: &str, tokens: Value| json!({ "accountItem": { "accountName": { "simpleText": name }, "serviceEndpoint": { "selectActiveIdentityEndpoint": { "supportedTokens": tokens } } } });
        let v = json!({ "contents": [
            item("Main", json!([{ "accountSigninToken": { "signinUrl": "/signin?authuser=0" } }])),
            item("Brand", json!([{ "accountSigninToken": { "signinUrl": "/signin?pageid=123&authuser=0" } }, { "pageIdToken": { "pageId": "123" } }])),
            item("Other account", json!([{ "accountSigninToken": { "signinUrl": "/signin?authuser=1" } }, { "pageIdToken": { "pageId": "456" } }])),
        ] });
        let l: Vec<(String, String)> = identities_in(&v).into_iter().map(|m| (m.name, m.page_id)).collect();
        assert_eq!(l, vec![("Main".to_string(), String::new()), ("Brand".to_string(), "123".to_string())]);
    }
}

#[cfg(test)]
mod live_tests {
    /// Signed in (with a saved sign-in), a stale one is renewed from the browser and the home
    /// feed comes back. Hits YouTube and reads the browser's cookies.
    #[test]
    #[ignore]
    fn signed_in_home() {
        crate::auth::load();
        assert!(crate::auth::signed_in(), "no saved sign-in");
        let page = super::home().unwrap();
        assert!(!page.items.is_empty());
        eprintln!("home: {} items, me: {:?}", page.items.len(), super::me().map(|m| m.handle.len()));
    }

    /// Going from related videos to theirs keeps finding new ones. Hits YouTube.
    #[test]
    #[ignore]
    fn related_goes_on() {
        let mut ids = vec!["dQw4w9WgXcQ".to_string()];
        for n in 0..8 {
            let before = ids.len();
            for i in super::related(&ids[n].clone()).unwrap().items {
                if let super::Item::Video(v) = i {
                    if !ids.contains(&v.id) {
                        ids.push(v.id);
                    }
                }
            }
            eprintln!("{n}: {} new", ids.len() - before);
        }
        assert!(ids.len() > 60, "only {}", ids.len());
    }

    /// A long playlist pages past its first 100 videos. Hits YouTube.
    #[test]
    #[ignore]
    fn playlist_pages() {
        let p = super::playlist("UUsBjURrPoezykLs9EqgamOA").unwrap();
        let n = |pg: &super::Page| pg.items.iter().filter(|i| matches!(i, super::Item::Video(_))).count();
        eprintln!("first: {} videos, cont {:?}", n(&p.page), p.page.cont.as_ref().map(|t| t.len()));
        let mut cont = p.page.cont.clone();
        let mut total = n(&p.page);
        for _ in 0..3 {
            let Some(t) = cont else { break };
            let m = super::more("browse", &t);
            match &m {
                Ok(pg) => eprintln!("more: {} videos ({} items), cont {:?}", n(pg), pg.items.len(), pg.cont.as_ref().map(|t| t.len())),
                Err(e) => eprintln!("more failed: {e}"),
            }
            let pg = m.unwrap();
            total += n(&pg);
            cont = pg.cont;
        }
        assert!(total > 150, "only {total}");
    }

    /// Hits YouTube; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn comments_parse() {
        let w = super::watch("dQw4w9WgXcQ", None).unwrap();
        let c = super::comments(&w.comments_cont.unwrap()).unwrap();
        assert!(!c.items.is_empty(), "no comments parsed");
        assert!(c.cont.is_some());
        let with_replies = c.items.iter().find(|x| x.replies_cont.is_some()).expect("a comment with replies");
        let r = super::comments(with_replies.replies_cont.as_ref().unwrap()).unwrap();
        assert!(!r.items.is_empty(), "no replies parsed");
        println!("{} comments, first: {} — {}", c.items.len(), c.items[0].author, c.items[0].text);
        println!("reply: {} — {}", r.items[0].author, r.items[0].text);
    }
}
