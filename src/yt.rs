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
    /// "New", "4K", "CC" (search results), and whether the channel is verified
    #[serde(skip)]
    pub badges: Vec<String>,
    #[serde(skip)]
    pub verified: bool,
    /// the dated part of a list it's in ("Today", "Yesterday", "Dec 17": your history)
    #[serde(skip)]
    pub section: String,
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
    /// the filter chips above the list (Home's topics, the related videos' "From <channel>")
    pub chips: Vec<Chip>,
    /// a channel's posts (its Posts tab)
    pub posts: Vec<Post>,
}

/// A post on a channel's Posts tab: text, and maybe a picture, a poll or a video.
#[derive(Clone, Debug, Default)]
pub struct Post {
    pub id: String,
    pub author: String,
    pub author_id: String,
    pub avatar: String,
    pub text: String,
    /// "2 years ago (edited)"
    pub published: String,
    pub likes: String,
    pub comments: String,
    /// the pictures (more than one: a carousel)
    pub images: Vec<String>,
    pub video: Option<Video>,
    /// a poll's choices, and "195K votes"
    pub poll: Vec<String>,
    pub votes: String,
}

fn post_renderer(r: &Value) -> Option<Post> {
    let id = s(r, "postId");
    if id.is_empty() {
        return None;
    }
    let att = r.get("backstageAttachment");
    let images = att
        .map(|a| {
            let mut pics = vec![];
            find_all(a, "backstageImageRenderer", &mut pics);
            pics.iter().map(|p| last_thumb(p.get("image"))).filter(|u| !u.is_empty()).collect()
        })
        .unwrap_or_default();
    let poll = att.and_then(|a| find(a, "pollRenderer"));
    Some(Post {
        id,
        author: r.get("authorText").map(text).unwrap_or_default(),
        author_id: r.pointer("/authorEndpoint/browseEndpoint/browseId").and_then(Value::as_str).unwrap_or("").to_string(),
        avatar: last_thumb(r.get("authorThumbnail")),
        text: r.get("contentText").map(post_text).unwrap_or_default(),
        published: r.get("publishedTimeText").map(text).unwrap_or_default(),
        likes: r.get("voteCount").map(text).unwrap_or_default(),
        comments: r.pointer("/actionButtons/commentActionButtonsRenderer/replyButton/buttonRenderer/text").map(text).unwrap_or_default(),
        images,
        video: att.and_then(|a| find(a, "videoRenderer")).and_then(video_renderer),
        poll: poll.and_then(|p| p.get("choices")).and_then(Value::as_array).map(|c| c.iter().map(|c| c.get("text").map(text).unwrap_or_default()).collect()).unwrap_or_default(),
        votes: poll.and_then(|p| p.get("totalVotes")).map(text).unwrap_or_default(),
    })
}

/// A post's text, with each link's real address where YouTube shows it shortened.
fn post_text(v: &Value) -> String {
    let Some(runs) = v.get("runs").and_then(Value::as_array) else { return text(v) };
    runs.iter()
        .map(|r| {
            let shown = s(r, "text");
            let url = r.pointer("/navigationEndpoint/urlEndpoint/url").and_then(Value::as_str).and_then(real_url);
            match url {
                Some(u) if shown.contains('.') && !shown.contains(char::is_whitespace) => u,
                _ => shown,
            }
        })
        .collect()
}

/// A filter chip: its label and the continuation that loads its list (None: the list as it
/// first came, "All").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chip {
    pub label: String,
    pub token: Option<String>,
}

/// The chips in a chip bar (`feedFilterChipBarRenderer`, `relatedChipCloudRenderer`, a
/// search's `chipCloudRenderer`), the selected one first: that's the list as it came ("All"),
/// and YouTube may put others before it.
fn chips_in(bar: &Value) -> Vec<Chip> {
    let mut found = vec![];
    find_all(bar, "chipCloudChipRenderer", &mut found);
    found.sort_by_key(|c| c.get("isSelected").and_then(Value::as_bool) != Some(true));
    found
        .into_iter()
        .filter_map(|c| {
            let label = c.get("text").map(text).unwrap_or_default();
            let token = c.pointer("/navigationEndpoint/continuationCommand/token").and_then(Value::as_str).map(str::to_string);
            let selected = c.get("isSelected").and_then(Value::as_bool).unwrap_or(false);
            // ("Custom feed" asks for a topic in a dialog of its own; its list has no videos)
            let custom = matches!(label.as_str(), "Custom feed" | "Your custom feed");
            (!label.is_empty() && (token.is_some() || selected) && !custom).then(|| Chip { label, token: if selected { None } else { token } })
        })
        .collect()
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
    /// "Most replayed": how much each stretch of the video is watched (0–1), in order
    pub heatmap: Vec<f32>,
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
    /// the banner picture across the top of the page
    pub banner: String,
    /// the first of its links ("fireship.dev", its address) and "and 2 more links"
    pub links: Option<(String, String, String)>,
    /// the token that loads its About (every link, when it joined, its views)
    pub about: String,
}

/// A channel's About, as YouTube shows it under "...more".
#[derive(Clone, Debug, Default)]
pub struct About {
    /// each link's title ("Courses"), what it shows ("fireship.dev") and its address
    pub links: Vec<(String, String, String)>,
    /// "847,749,817 views", "Joined Apr 7, 2017", "United States"
    pub views: String,
    pub joined: String,
    pub country: String,
}

/// Loads a channel's About from the token of its "...more".
pub fn channel_about(token: &str) -> Result<About, String> {
    let v = post("browse", json!({ "continuation": token }))?;
    let a = find(&v, "aboutChannelViewModel").ok_or("YouTube sent no About for this channel")?;
    let text = |k: &str| a.get(k).map(|t| t.get("content").and_then(Value::as_str).or(t.as_str()).unwrap_or("").to_string()).unwrap_or_default();
    let links = a
        .get("links")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let m = l.get("channelExternalLinkViewModel")?;
            let title = m.pointer("/title/content").and_then(Value::as_str).unwrap_or("").to_string();
            let label = m.pointer("/link/content").and_then(Value::as_str)?.to_string();
            let url = m
                .pointer("/link/commandRuns/0/onTap/innertubeCommand/urlEndpoint/url")
                .and_then(Value::as_str)
                .and_then(real_url)
                .unwrap_or_else(|| if label.contains("://") { label.clone() } else { format!("https://{label}") });
            Some((title, label, url))
        })
        .collect();
    Ok(About { links, views: text("viewCountText"), joined: text("joinedDateText"), country: text("country") })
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
    let verified = badges.iter().any(|b| s(b, "style").starts_with("BADGE_STYLE_TYPE_VERIFIED"));
    // the plain ones ("New", "4K", "CC"), and the newer kind; not "28 products" (shopping)
    let mut vms = vec![];
    find_all(r, "badgeViewModel", &mut vms);
    let mut labels: Vec<String> = badges.iter().filter(|b| s(b, "style") == "BADGE_STYLE_TYPE_SIMPLE").map(|b| s(b, "label")).chain(vms.iter().map(|b| s(b, "badgeText"))).filter(|l| !l.is_empty() && !l.contains("product")).collect();
    labels.dedup();
    let mut views = r.get("shortViewCountText").or_else(|| r.get("viewCountText")).map(text).unwrap_or_default();
    let mut published = r.get("publishedTimeText").map(text).unwrap_or_default();
    // a playlist's rows say both in one line: "1.2M views • 3 years ago"
    if let (true, Some(info)) = (views.is_empty() && published.is_empty(), r.get("videoInfo").map(text)) {
        let mut parts = info.split(" • ").map(str::trim);
        views = parts.next().unwrap_or("").to_string();
        published = parts.next().unwrap_or("").to_string();
    }
    Some(Video {
        id,
        title: r.get("title").map(text).unwrap_or_default(),
        channel: byline.map(text).unwrap_or_default(),
        channel_id: byline.map(channel_id_in).unwrap_or_default(),
        duration: if live { String::new() } else { duration },
        views,
        published,
        ts: 0,
        short: false,
        live,
        progress: find(r, "thumbnailOverlayResumePlaybackRenderer").and_then(|o| o.get("percentDurationWatched")).and_then(Value::as_u64).unwrap_or(0).min(100) as u8,
        feedback: None,
        avatar: last_thumb(find(r, "channelThumbnailWithLinkRenderer").and_then(|c| c.get("thumbnail"))),
        snippet: r.pointer("/detailedMetadataSnippets/0/snippetText").or_else(|| r.get("descriptionSnippet")).map(text).unwrap_or_default(),
        badges: labels,
        verified,
        section: String::new(),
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
            // the channel's picture beside the title
            v.avatar = last_thumb(meta.pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image"));
            if let Some(img) = r.get("contentImage") {
                v.progress = find(img, "thumbnailOverlayProgressBarViewModel").and_then(|o| o.get("startPercent")).and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
            }
            for p in parts {
                if is_views(&p) {
                    v.views = p;
                } else if is_count(&p) && !v.channel.is_empty() {
                    // (the related videos now say just "47K")
                    v.views = format!("{p} views");
                } else if is_date(&p) {
                    v.published = p;
                } else if v.channel.is_empty() && p != "Playlist" {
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
            let channel = parts.iter().find(|p| !is_views(p) && !is_date(p) && !["Playlist", "View full playlist"].contains(&p.as_str())).cloned().unwrap_or_default();
            Some(Item::Playlist(PlaylistItem { mix: id.starts_with("RD"), id, title, channel, thumb, count: badge }))
        }
        _ => None,
    }
}

/// "47K", "1.2M", "396" or "1,024": a bare view count.
fn is_count(p: &str) -> bool {
    let n = p.trim_end_matches(['K', 'M', 'B']);
    !n.is_empty() && n.len() + 1 >= p.len() && n.starts_with(|c: char| c.is_ascii_digit()) && n.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
}

/// "12K views", "No views" or "1.4K watching"; not a channel like "Regular Car Reviews".
fn is_views(p: &str) -> bool {
    let mut words = p.split_whitespace();
    let count = words.next().is_some_and(|n| is_count(n) || n.eq_ignore_ascii_case("no"));
    count && words.next().is_some_and(|w| ["view", "views", "watching"].contains(&w.to_lowercase().as_str()))
}

/// "4 hours ago", "2d ago", "Streamed 3 days ago" or "Premieres 1/2/27, 5:00 PM"; not a
/// channel like "Chicago Bulls" or "Premiere Gal".
fn is_date(p: &str) -> bool {
    let l = p.to_lowercase();
    l.contains(|c: char| c.is_ascii_digit()) && (l.ends_with(" ago") || ["streamed", "premiere", "scheduled"].iter().any(|w| l.starts_with(w)))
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
                    // a dated part of your history: its videos keep its title ("Today")
                    "itemSectionRenderer" => {
                        let start = page.items.len();
                        collect(x, page);
                        if let Some(title) = x.pointer("/header/itemSectionHeaderRenderer/title").map(text).filter(|t| !t.is_empty()) {
                            for i in &mut page.items[start..] {
                                if let Item::Video(v) = i {
                                    if v.section.is_empty() {
                                        v.section = title.clone();
                                    }
                                }
                            }
                        }
                    }
                    // (a post's own video stays in the post)
                    "backstagePostRenderer" => {
                        if let Some(p) = post_renderer(x) {
                            page.posts.push(p);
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

/// What a search is narrowed to, as YouTube's chips and Filters panel set it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SearchFilter {
    /// 0 anything, 1 videos, 9 Shorts, 2 channels, 3 playlists, 4 movies
    pub kind: u8,
    /// 0 any time, 2 today, 3 this week, 4 this month, 5 this year
    pub upload: u8,
    /// 0 any length, 4 under 3 minutes, 5 3–20 minutes, 2 over 20 minutes
    pub duration: u8,
    /// 0 relevance, 3 popularity
    pub sort: u8,
    /// features, one bit per field of YouTube's filters message (see `FEATURES`)
    pub features: u32,
}

impl SearchFilter {
    // The Filters panel, as YouTube's lists it now: label and value (for features, the
    // field number).
    pub const KINDS: [(&'static str, u8); 5] = [("Videos", 1), ("Shorts", 9), ("Channels", 2), ("Playlists", 3), ("Movies", 4)];
    pub const DURATION: [(&'static str, u8); 3] = [("Under 3 minutes", 4), ("3–20 minutes", 5), ("Over 20 minutes", 2)];
    pub const UPLOAD: [(&'static str, u8); 4] = [("Today", 2), ("This week", 3), ("This month", 4), ("This year", 5)];
    pub const FEATURES: [(&'static str, u32); 11] = [("Live", 8), ("4K", 14), ("HD", 4), ("Subtitles/CC", 5), ("Creative Commons", 6), ("360°", 15), ("VR180", 26), ("3D", 7), ("HDR", 25), ("Location", 23), ("Purchased", 9)];
    pub const SORT: [(&'static str, u8); 2] = [("Relevance", 0), ("Popularity", 3)];

    pub fn is_default(self) -> bool {
        self == Self::default()
    }

    /// How many filters are set.
    pub fn panel_count(self) -> usize {
        (self.kind > 0) as usize + (self.upload > 0) as usize + (self.duration > 0) as usize + (self.sort > 0) as usize + self.features.count_ones() as usize
    }

    /// YouTube's `params` for it: a small protobuf (sort = 1, filters = 2 { upload date = 1,
    /// type = 2, duration = 3, features... }), in base64.
    pub fn params(self) -> Option<String> {
        fn varint(mut n: u32, out: &mut Vec<u8>) {
            while n >= 0x80 {
                out.push((n as u8 & 0x7f) | 0x80);
                n >>= 7;
            }
            out.push(n as u8);
        }
        let mut f = vec![];
        for (field, v) in [(1, self.upload), (2, self.kind), (3, self.duration)] {
            if v > 0 {
                varint(field << 3, &mut f);
                varint(v as u32, &mut f);
            }
        }
        for n in 1..32 {
            if self.features & (1 << n) != 0 {
                varint(n << 3, &mut f);
                f.push(1);
            }
        }
        let mut out = vec![];
        if self.sort > 0 {
            out.extend([0x08, self.sort]);
        }
        if !f.is_empty() {
            out.push(0x12);
            varint(f.len() as u32, &mut out);
            out.extend(f);
        }
        (!out.is_empty()).then(|| base64(&out))
    }
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn search(query: &str, filter: SearchFilter) -> Result<Page, String> {
    let mut body = json!({ "query": query });
    if let Some(p) = filter.params() {
        body["params"] = json!(p);
    }
    let v = post("search", body)?;
    let mut page = Page::default();
    collect(v.get("contents").unwrap_or(&v), &mut page);
    dedupe(&mut page);
    // YouTube's chips (All, Shorts, Unwatched, Videos, Recently uploaded, Live)
    page.chips = v.get("header").and_then(|h| find(h, "chipCloudRenderer")).map(chips_in).unwrap_or_default();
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
    w.video.verified = owner.get("badges").is_some_and(|b| {
        let mut found = vec![];
        find_all(b, "metadataBadgeRenderer", &mut found);
        found.iter().any(|b| s(b, "style").starts_with("BADGE_STYLE_TYPE_VERIFIED"))
    });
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
        w.related.chips = find(sec, "relatedChipCloudRenderer").map(chips_in).unwrap_or_default();
    }
    // testing only: YT_TEST_RELATED=query shows that search's results as the related videos
    if let Ok(q) = std::env::var("YT_TEST_RELATED") {
        w.related = search(&q, SearchFilter::default())?;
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
    w.heatmap = heatmap(&v);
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

/// The "Most replayed" graph's points (kept in the page's entities, for popular videos).
fn heatmap(next: &Value) -> Vec<f32> {
    let mut lists = vec![];
    find_all(next, "macroMarkersListEntity", &mut lists);
    let Some(list) = lists.into_iter().filter_map(|l| l.get("markersList")).find(|l| s(l, "markerType") == "MARKER_TYPE_HEATMAP") else { return vec![] };
    let mut points: Vec<(f64, f32)> = list
        .get("markers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let start = s(m, "startMillis").parse::<f64>().ok()?;
            Some((start, m.get("intensityScoreNormalized")?.as_f64()? as f32))
        })
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    points.into_iter().map(|p| p.1.clamp(0.0, 1.0)).collect()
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
    page.chips = v.get("contents").and_then(|c| find(c, "feedFilterChipBarRenderer")).map(chips_in).unwrap_or_default();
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
    edit_playlist("WL", id, add)
}

/// Adds a video to (or removes it from) one of your playlists.
pub fn edit_playlist(playlist: &str, id: &str, add: bool) -> Result<(), String> {
    let action = if add { json!({ "addedVideoId": id, "action": "ACTION_ADD_VIDEO" }) } else { json!({ "removedVideoId": id, "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID" }) };
    let v = post("browse/edit_playlist", json!({ "playlistId": playlist, "actions": [action] }))?;
    if v.get("status").and_then(Value::as_str).unwrap_or("STATUS_SUCCEEDED") == "STATUS_SUCCEEDED" { Ok(()) } else { Err("YouTube didn't accept the change".into()) }
}

/// One of your playlists in the "Save to" list.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveOption {
    pub id: String,
    pub title: String,
    /// "PRIVATE", "UNLISTED" or "PUBLIC"
    pub privacy: String,
    /// the video is in it
    pub has: bool,
}

/// Your playlists (Watch later first), and which ones a video is in.
pub fn save_options(id: &str) -> Result<Vec<SaveOption>, String> {
    let v = post("playlist/get_add_to_playlist", json!({ "videoIds": [id], "excludeWatchLater": false }))?;
    let out = save_options_in(&v);
    if out.is_empty() && find(&v, "addToPlaylistRenderer").is_none() {
        return Err("Sign in to save videos to your playlists.".into());
    }
    Ok(out)
}

fn save_options_in(v: &Value) -> Vec<SaveOption> {
    let mut opts = vec![];
    find_all(v, "playlistAddToOptionRenderer", &mut opts);
    opts.iter()
        .filter_map(|o| {
            let id = s(o, "playlistId");
            (!id.is_empty()).then(|| SaveOption {
                title: o.get("title").map(text).filter(|t| !t.is_empty()).unwrap_or_else(|| if id == "WL" { "Watch later".into() } else { id.clone() }),
                privacy: s(o, "privacy"),
                has: !matches!(s(o, "containsSelectedVideos").as_str(), "" | "NONE"),
                id,
            })
        })
        .collect()
}

/// One of your notifications (signed in).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notification {
    pub text: String,
    /// "2 hours ago"
    pub when: String,
    pub avatar: String,
    pub thumb: String,
    /// where it leads ("/watch?v=…", "/@channel", …)
    pub url: String,
    pub read: bool,
}

/// Your notifications, newest first; with none, what YouTube says instead.
pub fn notifications() -> Result<(Vec<Notification>, String), String> {
    let v = post("notification/get_notification_menu", json!({ "notificationsMenuRequestType": "NOTIFICATIONS_MENU_REQUEST_TYPE_INBOX" }))?;
    Ok(notifications_in(&v))
}

fn notifications_in(v: &Value) -> (Vec<Notification>, String) {
    let mut found = vec![];
    find_all(v, "notificationRenderer", &mut found);
    let list = found
        .iter()
        .map(|n| {
            let ep = n.get("navigationEndpoint");
            let url = ep.and_then(|e| e.pointer("/commandMetadata/webCommandMetadata/url")).and_then(Value::as_str).map(str::to_string);
            let video = ep.and_then(|e| e.pointer("/watchEndpoint/videoId")).and_then(Value::as_str);
            Notification {
                text: n.get("shortMessage").map(text).unwrap_or_default(),
                when: n.get("sentTimeText").map(text).unwrap_or_default(),
                avatar: last_thumb(n.get("thumbnail")),
                thumb: last_thumb(n.get("videoThumbnail")),
                url: url.or_else(|| video.map(|id| format!("/watch?v={id}"))).unwrap_or_default(),
                read: n.get("read").and_then(Value::as_bool).unwrap_or(true),
            }
        })
        .filter(|n| !n.text.is_empty())
        .collect();
    let empty = find(v, "backgroundPromoRenderer").map(|b| [b.get("title").map(text).unwrap_or_default(), b.get("bodyText").map(text).unwrap_or_default()].iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
    (list, empty)
}

/// How many notifications you haven't seen.
pub fn unseen_notifications() -> Result<u32, String> {
    let v = post("notification/get_unseen_count", json!({}))?;
    Ok(find(&v, "unseenCount").and_then(Value::as_u64).unwrap_or(0) as u32)
}

/// Makes a playlist with the video in it; its id.
pub fn create_playlist(title: &str, privacy: &str, id: &str) -> Result<String, String> {
    let v = post("playlist/create", json!({ "title": title, "privacyStatus": privacy, "videoIds": [id] }))?;
    v.get("playlistId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "YouTube didn't make the playlist".into())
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
    Posts,
    /// what a search within the channel found
    Search,
}

impl ChannelTab {
    pub const ALL: [ChannelTab; 5] = [Self::Videos, Self::Shorts, Self::Live, Self::Playlists, Self::Posts];
    pub fn label(self) -> &'static str {
        match self {
            Self::Videos => "Videos",
            Self::Shorts => "Shorts",
            Self::Live => "Live",
            Self::Playlists => "Playlists",
            Self::Posts => "Posts",
            Self::Search => "Search",
        }
    }
    fn params(self) -> &'static str {
        match self {
            Self::Videos => "EgZ2aWRlb3PyBgQKAjoA",
            Self::Shorts => "EgZzaG9ydHPyBgUKA5oBAA==",
            Self::Live => "EgdzdHJlYW1z8gYECgJ6AA==",
            Self::Playlists => "EglwbGF5bGlzdHPyBgQKAkIA",
            Self::Posts => "EgVwb3N0c_IGBAoCSgA=",
            Self::Search => "EgZzZWFyY2jyBgQKAloA",
        }
    }
}

pub fn channel(id: &str, tab: ChannelTab) -> Result<Channel, String> {
    let v = post("browse", json!({ "browseId": id, "params": tab.params() }))?;
    Ok(channel_from(&v, id, tab))
}

/// Searches within a channel's videos.
pub fn channel_search(id: &str, query: &str) -> Result<Channel, String> {
    let v = post("browse", json!({ "browseId": id, "params": ChannelTab::Search.params(), "query": query }))?;
    Ok(channel_from(&v, id, ChannelTab::Search))
}

fn channel_from(v: &Value, id: &str, tab: ChannelTab) -> Channel {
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
        // (sized 1060 to 2560 wide: the first past 1500 is sharp enough)
        if let Some(srcs) = find(h, "imageBannerViewModel").and_then(|b| b.pointer("/image/sources")).and_then(Value::as_array) {
            let pick = srcs.iter().find(|s| s.get("width").and_then(Value::as_u64).unwrap_or(0) >= 1500).or(srcs.last());
            ch.banner = pick.map(|p| https(&s(p, "url"))).unwrap_or_default();
        }
        if let Some(a) = find(h, "attributionViewModel") {
            let label = a.pointer("/text/content").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let url = a.pointer("/text/commandRuns/0/onTap/innertubeCommand/urlEndpoint/url").and_then(Value::as_str).and_then(real_url);
            let more = a.pointer("/suffix/content").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if let Some(url) = url.filter(|_| !label.is_empty()) {
                ch.links = Some((label, url, more));
            }
        }
        // (both "...more" and "and 2 more links" open the About)
        ch.about = find(h, "continuationCommand").and_then(|c| c.get("token")).and_then(Value::as_str).unwrap_or("").to_string();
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
    ch
}

pub struct Playlist {
    pub title: String,
    pub channel: String,
    pub description: String,
    /// what YouTube says about it: "Private", "232 videos", "1,211 views", "Last updated on ..."
    pub stats: Vec<String>,
    pub page: Page,
}

/// A playlist header's owner and numbers: the old header (Watch later, Liked videos) has them
/// as fields, the new one as metadata parts ("by Someone"; "Playlist", "Private", "232 videos").
fn playlist_header(h: &Value) -> (String, Vec<String>) {
    if let Some(o) = h.get("playlistHeaderRenderer") {
        let owner = o.get("ownerText").map(text).unwrap_or_default();
        let mut stats: Vec<String> = ["numVideosText", "viewCountText"].iter().filter_map(|k| o.get(*k)).map(text).collect();
        if let Some(b) = o.pointer("/byline").and_then(Value::as_array) {
            stats.extend(b.iter().filter_map(|b| b.pointer("/playlistBylineRenderer/text")).map(text).filter(|t| t.starts_with("Last updated") || t.starts_with("Updated")));
        }
        stats.retain(|s| !s.is_empty());
        stats.dedup();
        return (owner, stats);
    }
    let mut parts = vec![];
    find_all(h, "metadataParts", &mut parts);
    let mut owner = String::new();
    let mut stats = vec![];
    for p in parts.iter().filter_map(|v| v.as_array()).flatten() {
        if let Some(by) = p.pointer("/avatarStack/avatarStackViewModel/text/content").and_then(Value::as_str) {
            owner = by.strip_prefix("by ").unwrap_or(by).trim().to_string();
        } else if let Some(t) = p.pointer("/text/content").and_then(Value::as_str) {
            let t = t.trim();
            if let Some(by) = t.strip_prefix("by ") {
                owner = by.to_string();
            } else if !t.is_empty() && t != "Playlist" {
                stats.push(t.to_string());
            }
        }
    }
    (owner, stats)
}

pub fn playlist(id: &str) -> Result<Playlist, String> {
    let v = post("browse", json!({ "browseId": format!("VL{id}") }))?;
    let mut page = Page::default();
    collect(v.get("contents").unwrap_or(&v), &mut page);
    dedupe(&mut page);
    if find(&v, "playlistVideoListRenderer").is_some() {
        page.cont = list_cont(&v);
    }
    let title = v.pointer("/metadata/playlistMetadataRenderer/title").and_then(Value::as_str).unwrap_or("Playlist").to_string();
    let (mut channel, stats) = v.get("header").map(playlist_header).unwrap_or_default();
    // (a header that doesn't say whose it is: when every video is from one channel, that's it)
    if channel.is_empty() {
        let mut chans = page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.channel.as_str()) } else { None });
        if let Some(first) = chans.next().filter(|c| !c.is_empty()) {
            if chans.all(|c| c == first) {
                channel = first.to_string();
            }
        }
    }
    let description = v.pointer("/metadata/playlistMetadataRenderer/description").and_then(Value::as_str).unwrap_or("").trim().to_string();
    Ok(Playlist { title, channel, description, stats, page })
}

/// A playlist's next 100 videos. (Your own playlists have a second continuation below the
/// list, for the section YouTube adds under it, which pages nothing of the playlist.)
fn list_cont(v: &Value) -> Option<String> {
    let items = find(v, "playlistVideoListRenderer")?.get("contents")?.as_array()?;
    let last = items.last()?;
    let c = find(last, "continuationItemRenderer").or_else(|| find(last, "continuationItemViewModel"))?;
    find(c, "continuationCommand").and_then(|c| c.get("token")).and_then(Value::as_str).map(str::to_string)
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

/// The seconds in a link's start time: "90", "90s", "1m30s" or "1h2m3s". 0 if it isn't one.
fn link_time(t: &str) -> f64 {
    let (mut total, mut num) = (0.0, String::new());
    for c in t.chars() {
        let unit = match c.to_ascii_lowercase() {
            '0'..='9' | '.' => {
                num.push(c);
                continue;
            }
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => return 0.0,
        };
        total += num.parse::<f64>().unwrap_or(0.0) * unit;
        num.clear();
    }
    total + num.parse::<f64>().unwrap_or(0.0)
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
    // (older links have it after a #, embedded players' call it "start")
    let hash = || url.split_once('#').and_then(|(_, h)| h.split('&').find_map(|kv| kv.strip_prefix("t="))).map(str::to_string);
    let t = q("t").or_else(hash).or_else(|| q("start")).map_or(0.0, |t| link_time(&t));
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
    fn own_playlists_page_their_videos_not_the_section_below() {
        let v = json!({"contents": {"sectionListRenderer": {"contents": [
            {"itemSectionRenderer": {"contents": [{"playlistVideoListRenderer": {"contents": [
                {"playlistVideoRenderer": {"videoId": "aaaaaaaaaaa"}},
                {"continuationItemRenderer": {"continuationEndpoint": {"commandExecutorCommand": {"commands": [
                    {"playlistVotingRefreshPopupCommand": {}},
                    {"continuationCommand": {"request": "CONTINUATION_REQUEST_TYPE_BROWSE", "token": "list"}}
                ]}}}}
            ]}}]}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "section"}}}}
        ]}}});
        assert_eq!(list_cont(&v).as_deref(), Some("list"));
        // the end of the list
        let end = json!({"playlistVideoListRenderer": {"contents": [{"playlistVideoRenderer": {"videoId": "aaaaaaaaaaa"}}]}});
        assert_eq!(list_cont(&end), None);
    }

    /// Home's chips as YouTube sends them to some accounts: "All" isn't the first.
    #[test]
    fn the_selected_chip_comes_first() {
        let chip = |label: &str, token: &str| json!({"chipCloudChipRenderer": {"text": {"simpleText": label}, "navigationEndpoint": {"continuationCommand": {"token": token}}}});
        let all = json!({"chipCloudChipRenderer": {"text": {"simpleText": "All"}, "isSelected": true}});
        let labels = |bar: Value| chips_in(&bar).into_iter().map(|c| (c.label, c.token)).collect::<Vec<_>>();
        let want = vec![("All".to_string(), None), ("Gaming".to_string(), Some("g".to_string())), ("Music".to_string(), Some("m".to_string()))];
        assert_eq!(labels(json!({"contents": [chip("Your custom feed", "c"), all, chip("Gaming", "g"), chip("Music", "m")]})), want);
        // any other chip before it, too
        assert_eq!(labels(json!({"contents": [chip("Gaming", "g"), all, chip("Music", "m")]})), want);
    }

    #[test]
    fn search_params_match_youtube() {
        let f = |kind, upload, duration, sort, features| SearchFilter { kind, upload, duration, sort, features }.params();
        assert_eq!(f(0, 0, 0, 0, 0), None);
        assert_eq!(f(1, 0, 0, 0, 0).as_deref(), Some("EgIQAQ=="));
        assert_eq!(f(2, 0, 0, 0, 0).as_deref(), Some("EgIQAg=="));
        assert_eq!(f(1, 0, 0, 2, 0).as_deref(), Some("CAISAhAB"));
        assert_eq!(f(0, 2, 0, 0, 0).as_deref(), Some("EgIIAg=="));
        assert_eq!(f(0, 0, 1, 0, 0).as_deref(), Some("EgIYAQ=="));
        // (what YouTube's own Filters dialog links to now)
        assert_eq!(f(0, 0, 4, 0, 0).as_deref(), Some("EgIYBA=="));
        assert_eq!(f(0, 0, 5, 0, 0).as_deref(), Some("EgIYBQ=="));
        assert_eq!(f(0, 5, 0, 0, 0).as_deref(), Some("EgIIBQ=="));
        assert_eq!(f(0, 0, 0, 3, 0).as_deref(), Some("CAM="));
        assert_eq!(f(0, 0, 0, 0, 1 << 26).as_deref(), Some("EgPQAQE="));
        assert_eq!(f(0, 0, 0, 0, 1 << 23).as_deref(), Some("EgO4AQE="));
        assert_eq!(f(0, 0, 0, 0, 1 << 9).as_deref(), Some("EgJIAQ=="));
        assert_eq!(f(0, 0, 0, 0, 1 << 15).as_deref(), Some("EgJ4AQ=="));
        assert_eq!(f(0, 0, 0, 0, 1 << 8).as_deref(), Some("EgJAAQ=="));
        assert_eq!(f(0, 0, 0, 0, 1 << 14).as_deref(), Some("EgJwAQ=="));
        assert_eq!(f(9, 0, 0, 0, 0).as_deref(), Some("EgIQCQ=="));
        // a field past 15 takes two bytes
        assert_eq!(f(0, 0, 0, 0, 1 << 25).as_deref(), Some("EgPIAQE="));
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn badges_parse() {
        let r = serde_json::json!({
            "videoId": "dQw4w9WgXcQ",
            "title": { "runs": [{ "text": "x" }] },
            "ownerBadges": [{ "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_VERIFIED_ARTIST" } }],
            "badges": [
                { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "4K" } },
                { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "28 products" } },
                { "badgeViewModel": { "badgeText": "New" } }
            ]
        });
        let v = video_renderer(&r).unwrap();
        assert!(v.verified && !v.live);
        assert_eq!(v.badges, ["4K", "New"]);
    }

    #[test]
    fn history_sections_parse() {
        let v = json!({"contents": [
            {"itemSectionRenderer": {"header": {"itemSectionHeaderRenderer": {"title": {"runs": [{"text": "Today"}]}}},
                "contents": [{"videoRenderer": {"videoId": "aaaaaaaaaaa", "title": {"simpleText": "A"}}}, {"videoRenderer": {"videoId": "bbbbbbbbbbb", "title": {"simpleText": "B"}}}]}},
            {"itemSectionRenderer": {"header": {"itemSectionHeaderRenderer": {"title": {"simpleText": "Dec 17"}}},
                "contents": [{"videoRenderer": {"videoId": "ccccccccccc", "title": {"simpleText": "C"}}}]}},
            {"itemSectionRenderer": {"contents": [{"videoRenderer": {"videoId": "ddddddddddd", "title": {"simpleText": "D"}}}]}}
        ]});
        let mut page = Page::default();
        collect(&v, &mut page);
        let s: Vec<&str> = page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.section.as_str()) } else { None }).collect();
        assert_eq!(s, ["Today", "Today", "Dec 17", ""]);
    }

    #[test]
    fn playlist_row_parse() {
        let r = json!({"videoId": "abcdefghijk", "title": {"runs": [{"text": "A"}]}, "shortBylineText": {"runs": [{"text": "SimpleFlips"}]},
            "videoInfo": {"runs": [{"text": "1.2M views"}, {"text": " • "}, {"text": "3 years ago"}]}});
        let v = video_renderer(&r).unwrap();
        assert_eq!((v.channel.as_str(), v.views.as_str(), v.published.as_str()), ("SimpleFlips", "1.2M views", "3 years ago"));
    }

    #[test]
    fn playlist_header_parse() {
        let new = json!({"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {"metadata": {"contentMetadataViewModel": {"metadataRows": [
            {"metadataParts": [{"avatarStack": {"avatarStackViewModel": {"text": {"content": "by Someone"}}}}]},
            {"metadataParts": [{"text": {"content": "Playlist"}}, {"text": {"content": "Private"}}, {"text": {"content": "232 videos"}}, {"text": {"content": "1,211 views"}}]}
        ]}}}}}});
        assert_eq!(playlist_header(&new), ("Someone".to_string(), vec!["Private".to_string(), "232 videos".into(), "1,211 views".into()]));
        let old = json!({"playlistHeaderRenderer": {
            "ownerText": {"runs": [{"text": "Someone"}]},
            "numVideosText": {"runs": [{"text": "13"}, {"text": " videos"}]},
            "viewCountText": {"simpleText": "No views"},
            "byline": [{"playlistBylineRenderer": {"text": {"runs": [{"text": "13"}, {"text": " videos"}]}}},
                       {"playlistBylineRenderer": {"text": {"runs": [{"text": "Last updated on "}, {"text": "Dec 10, 2026"}]}}}]
        }});
        assert_eq!(playlist_header(&old), ("Someone".to_string(), vec!["13 videos".to_string(), "No views".into(), "Last updated on Dec 10, 2026".into()]));
    }

    #[test]
    fn posts_parse() {
        let v = serde_json::json!({ "contents": [{ "backstagePostThreadRenderer": { "post": { "backstagePostRenderer": {
            "postId": "Ugkx1",
            "authorText": { "runs": [{ "text": "Fireship" }] },
            "authorEndpoint": { "browseEndpoint": { "browseId": "UCsBjURrPoezykLs9EqgamOA" } },
            "authorThumbnail": { "thumbnails": [{ "url": "//yt3.example/a=s32" }, { "url": "//yt3.example/a=s76" }] },
            "contentText": { "runs": [
                { "text": "Save at " },
                { "text": "fireship.io/cour...", "navigationEndpoint": { "urlEndpoint": { "url": "https://www.youtube.com/redirect?event=x&q=https%3A%2F%2Ffireship.io%2Fcourses" } } },
                { "text": " today." }
            ] },
            "backstageAttachment": { "pollRenderer": { "choices": [{ "text": { "runs": [{ "text": "Yes" }] } }, { "text": { "runs": [{ "text": "No" }] } }], "totalVotes": { "simpleText": "195K votes" } } },
            "publishedTimeText": { "runs": [{ "text": "2 years ago" }] },
            "voteCount": { "simpleText": "1.3K" },
            "actionButtons": { "commentActionButtonsRenderer": { "replyButton": { "buttonRenderer": { "text": { "simpleText": "81" } } } } }
        } } } }, { "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": "next" } } } }] });
        let mut page = Page::default();
        collect(&v, &mut page);
        assert_eq!(page.posts.len(), 1);
        assert!(page.items.is_empty());
        assert_eq!(page.cont.as_deref(), Some("next"));
        let p = &page.posts[0];
        assert_eq!((p.author.as_str(), p.author_id.as_str(), p.avatar.as_str()), ("Fireship", "UCsBjURrPoezykLs9EqgamOA", "https://yt3.example/a=s76"));
        assert_eq!(p.text, "Save at https://fireship.io/courses today.");
        assert_eq!((p.published.as_str(), p.likes.as_str(), p.comments.as_str()), ("2 years ago", "1.3K", "81"));
        assert_eq!(p.poll, ["Yes", "No"]);
        assert_eq!(p.votes, "195K votes");
    }

    #[test]
    fn bare_counts_are_views() {
        for c in ["47K", "1.2M", "396", "1,024", "2B"] {
            assert!(is_count(c), "{c}");
        }
        for c in ["", "K", "2d ago", "Playlist", "Toto, a-ha", "1KK", "Rick Astley"] {
            assert!(!is_count(c), "{c}");
        }
        let r = json!({ "contentId": "dQw4w9WgXcQ", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "metadata": { "lockupMetadataViewModel": {
            "title": { "content": "Song" },
            "metadata": { "contentMetadataViewModel": { "metadataRows": [
                { "metadataParts": [{ "text": { "content": "Rick Astley" } }] },
                { "metadataParts": [{ "text": { "content": "47K" } }, { "text": { "content": "2d ago" } }] } ] } } } } });
        let Some(Item::Video(v)) = lockup(&r) else { panic!() };
        assert_eq!((v.channel.as_str(), v.views.as_str(), v.published.as_str()), ("Rick Astley", "47K views", "2d ago"));
    }

    #[test]
    fn channel_names_arent_views_or_dates() {
        let item = |kind: &str, id: &str, rows: &[&[&str]]| {
            let rows: Vec<Value> = rows.iter().map(|r| json!({ "metadataParts": r.iter().map(|t| json!({ "text": { "content": t } })).collect::<Vec<_>>() })).collect();
            lockup(&json!({ "contentId": id, "contentType": format!("LOCKUP_CONTENT_TYPE_{kind}"), "metadata": { "lockupMetadataViewModel": {
                "title": { "content": "Title" },
                "metadata": { "contentMetadataViewModel": { "metadataRows": rows } } } } }))
        };
        let video = |rows: &[&[&str]]| {
            let Some(Item::Video(v)) = item("VIDEO", "dQw4w9WgXcQ", rows) else { panic!() };
            (v.channel, v.views, v.published)
        };
        let owner = |rows: &[&[&str]]| {
            let Some(Item::Playlist(p)) = item("PLAYLIST", "PLabc", rows) else { panic!() };
            p.channel
        };
        let is = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        for c in ["Regular Car Reviews", "The View", "Imagine Dragons", "Chicago Bulls", "Watching Paint Dry", "Premiere Gal", "Playlist Kings", "Fireship"] {
            assert_eq!(video(&[&[c], &["12K views", "4 hours ago"]]), is(c, "12K views", "4 hours ago"));
            assert_eq!(video(&[&[c], &["81K", "2d ago"], &[]]), is(c, "81K views", "2d ago"));
            assert_eq!(owner(&[&[c, "Playlist"], &["Updated 7 days ago"], &["View full playlist"]]), c);
        }
        assert_eq!(video(&[&["Lofi Girl"], &["5.3K watching"]]), is("Lofi Girl", "5.3K watching", ""));
        assert_eq!(video(&[&["NBA"], &["No views", "Streamed 50 min ago"]]), is("NBA", "No views", "Streamed 50 min ago"));
        assert_eq!(video(&[&["NBA"], &["Premieres 1/2/27, 5:00 PM"]]), is("NBA", "", "Premieres 1/2/27, 5:00 PM"));
        // a channel's own page doesn't repeat its name
        assert_eq!(video(&[&["1 view", "1 minute ago"]]), is("", "1 view", "1 minute ago"));
        assert_eq!(owner(&[&["Playlist"], &["View full playlist"]]), "");
    }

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
    fn links_start_where_they_say() {
        let at = |link: &str| match parse_link(link) {
            Some(Link::Video { id, t, .. }) if id == "dQw4w9WgXcQ" => t,
            other => panic!("{link}: {other:?}"),
        };
        for (t, want) in [("90", 90.0), ("90s", 90.0), ("1m30s", 90.0), ("1m30", 90.0), ("2m", 120.0), ("1h2m3s", 3723.0), ("1H", 3600.0), ("", 0.0), ("soon", 0.0), ("inf", 0.0)] {
            assert_eq!(at(&format!("https://youtu.be/dQw4w9WgXcQ?t={t}")), want, "{t}");
            assert_eq!(at(&format!("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t={t}&list=PL123")), want, "{t}");
            assert_eq!(at(&format!("https://www.youtube.com/watch?v=dQw4w9WgXcQ#t={t}")), want, "{t}");
        }
        assert_eq!(at("https://youtu.be/dQw4w9WgXcQ#t=1m30s"), 90.0);
        assert_eq!(at("https://www.youtube.com/embed/dQw4w9WgXcQ?start=90"), 90.0);
        assert_eq!(at("https://youtu.be/dQw4w9WgXcQ"), 0.0);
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
mod save_tests {
    #[test]
    fn save_options_parse() {
        let v = serde_json::json!({"contents": [{"addToPlaylistRenderer": {"playlists": [
            {"playlistAddToOptionRenderer": {"playlistId": "WL", "title": {"simpleText": "Watch later"}, "containsSelectedVideos": "NONE", "privacy": "PRIVATE"}},
            {"playlistAddToOptionRenderer": {"playlistId": "PLx", "title": {"simpleText": "Songs"}, "containsSelectedVideos": "ALL", "privacy": "PUBLIC"}}
        ]}}]});
        let o = super::save_options_in(&v);
        assert_eq!(o.len(), 2);
        assert_eq!((o[0].id.as_str(), o[0].title.as_str(), o[0].has), ("WL", "Watch later", false));
        assert_eq!((o[1].id.as_str(), o[1].title.as_str(), o[1].has, o[1].privacy.as_str()), ("PLx", "Songs", true, "PUBLIC"));
    }

    #[test]
    fn notifications_parse() {
        let v = serde_json::json!({"actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {"sections": [{"multiPageMenuNotificationSectionRenderer": {"items": [
            {"notificationRenderer": {
                "thumbnail": {"thumbnails": [{"url": "https://yt3.ggpht.com/a=s48"}, {"url": "https://yt3.ggpht.com/a=s88"}]},
                "videoThumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"}]},
                "shortMessage": {"simpleText": "Channel uploaded: A video"},
                "sentTimeText": {"simpleText": "2 hours ago"},
                "navigationEndpoint": {"commandMetadata": {"webCommandMetadata": {"url": "/watch?v=abcdefghijk"}}, "watchEndpoint": {"videoId": "abcdefghijk"}},
                "read": false
            }},
            {"notificationRenderer": {
                "shortMessage": {"runs": [{"text": "Someone replied: "}, {"text": "nice"}]},
                "sentTimeText": {"simpleText": "1 day ago"},
                "navigationEndpoint": {"watchEndpoint": {"videoId": "zyxwvutsrqp"}},
                "read": true
            }},
            {"continuationItemRenderer": {}}
        ]}}]}}}}]});
        let (list, empty) = super::notifications_in(&v);
        assert!(empty.is_empty());
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].text.as_str(), list[0].when.as_str(), list[0].url.as_str(), list[0].read), ("Channel uploaded: A video", "2 hours ago", "/watch?v=abcdefghijk", false));
        assert_eq!(list[0].avatar, "https://yt3.ggpht.com/a=s88");
        assert_eq!((list[1].text.as_str(), list[1].url.as_str(), list[1].read), ("Someone replied: nice", "/watch?v=zyxwvutsrqp", true));
        let none = serde_json::json!({"sections": [{"backgroundPromoRenderer": {"title": {"simpleText": "Your notifications live here"}, "bodyText": {"simpleText": "Subscribe to get notified."}}}]});
        assert_eq!(super::notifications_in(&none), (vec![], "Your notifications live here\nSubscribe to get notified.".to_string()));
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

    /// Probe: dumps the notification answers to NOTIF_DUMP (a folder). Signed in.
    #[test]
    #[ignore]
    fn notifications_probe() {
        crate::auth::load();
        assert!(crate::auth::signed_in(), "no saved sign-in");
        let dir = std::env::var("NOTIF_DUMP").unwrap();
        let c = super::post("notification/get_unseen_count", serde_json::json!({})).unwrap();
        std::fs::write(format!("{dir}/unseen.json"), serde_json::to_string_pretty(&c).unwrap()).unwrap();
        let m = super::post("notification/get_notification_menu", serde_json::json!({ "notificationsMenuRequestType": "NOTIFICATIONS_MENU_REQUEST_TYPE_INBOX" })).unwrap();
        std::fs::write(format!("{dir}/menu.json"), serde_json::to_string_pretty(&m).unwrap()).unwrap();
        let a = super::post("playlist/get_add_to_playlist", serde_json::json!({ "videoIds": ["dQw4w9WgXcQ"], "excludeWatchLater": false })).unwrap();
        std::fs::write(format!("{dir}/add.json"), serde_json::to_string_pretty(&a).unwrap()).unwrap();
    }

    /// Probe: dumps the signed-in home and a watch page's /next to NOTIF_DUMP.
    #[test]
    #[ignore]
    fn chips_probe() {
        crate::auth::load();
        let dir = std::env::var("NOTIF_DUMP").unwrap();
        let h = super::post("browse", serde_json::json!({ "browseId": "FEwhat_to_watch" })).unwrap();
        std::fs::write(format!("{dir}/home.json"), serde_json::to_string_pretty(&h).unwrap()).unwrap();
        let n = super::post("next", serde_json::json!({ "videoId": "dQw4w9WgXcQ" })).unwrap();
        std::fs::write(format!("{dir}/next.json"), serde_json::to_string_pretty(&n).unwrap()).unwrap();
        let ch = super::post("browse", serde_json::json!({ "browseId": "UCsBjURrPoezykLs9EqgamOA" })).unwrap();
        std::fs::write(format!("{dir}/channel.json"), serde_json::to_string_pretty(&ch).unwrap()).unwrap();
        // comments of a video with a pinned one
        let w = super::watch(&std::env::var("VID").unwrap_or("5C_HPTJg5ek".into()), None).unwrap();
        let c = super::post("next", serde_json::json!({ "continuation": w.comments_cont.unwrap() })).unwrap();
        std::fs::write(format!("{dir}/comments.json"), serde_json::to_string_pretty(&c).unwrap()).unwrap();
    }

    /// A search within a channel finds its videos. Hits YouTube.
    #[test]
    #[ignore]
    fn channel_search_live() {
        let c = super::channel_search("UCBJycsmduvYEL83R_U4JriQ", "iphone").unwrap();
        let vids: Vec<&super::Video> = c.videos.items.iter().filter_map(|i| if let super::Item::Video(v) = i { Some(v) } else { None }).collect();
        eprintln!("{} ({}): {} videos, cont {}, first {:?}", c.info.name, c.info.subs, vids.len(), c.videos.cont.is_some(), vids.iter().take(3).map(|v| (&v.title, &v.channel)).collect::<Vec<_>>());
        assert!(vids.len() > 5);
        assert!(vids.iter().all(|v| v.channel_id == "UCBJycsmduvYEL83R_U4JriQ"));
        if let Some(t) = &c.videos.cont {
            let more = super::more("browse", t).unwrap();
            eprintln!("more: {} items", more.items.len());
        }
    }

    /// Search filters change what YouTube sends; the related chips and a channel's banner
    /// and links come through. Hits YouTube.
    #[test]
    #[ignore]
    fn about_live() {
        let ch = super::channel("UCsBjURrPoezykLs9EqgamOA", super::ChannelTab::Videos).unwrap();
        assert!(!ch.about.is_empty(), "no About token");
        let a = super::channel_about(&ch.about).unwrap();
        eprintln!("{a:?}");
        assert!(a.links.len() >= 2 && a.links.iter().all(|l| l.2.starts_with("http")));
        assert!(a.joined.starts_with("Joined") && a.views.ends_with("views"));
    }

    #[test]
    #[ignore]
    fn filters_live() {
        use super::{Item, SearchFilter};
        let kinds = |p: &super::Page| p.items.iter().map(|i| match i { Item::Video(v) if v.short => 'S', Item::Video(v) if v.live => 'L', Item::Video(_) => 'V', Item::Channel(_) => 'C', Item::Playlist(_) => 'P' }).collect::<String>();
        let q = "lofi";
        let all = super::search(q, SearchFilter::default()).unwrap();
        eprintln!("all: {}", kinds(&all));
        let ch = super::search(q, SearchFilter { kind: 2, ..Default::default() }).unwrap();
        eprintln!("channels: {}", kinds(&ch));
        assert!(ch.items.len() > 3 && ch.items.iter().all(|i| matches!(i, Item::Channel(_))));
        let pl = super::search(q, SearchFilter { kind: 3, ..Default::default() }).unwrap();
        eprintln!("playlists: {}", kinds(&pl));
        assert!(pl.items.len() > 3 && pl.items.iter().all(|i| matches!(i, Item::Playlist(_))));
        let live = super::search(q, SearchFilter { features: 1 << 8, ..Default::default() }).unwrap();
        eprintln!("live: {}", kinds(&live));
        assert!(live.items.iter().filter(|i| matches!(i, Item::Video(v) if v.live)).count() > 3);
        let shorts = super::search(q, SearchFilter { kind: 9, ..Default::default() }).unwrap();
        eprintln!("shorts: {}", kinds(&shorts));
        assert!(shorts.items.iter().filter(|i| matches!(i, Item::Video(v) if v.short)).count() > 3);
        let today = super::search(q, SearchFilter { upload: 2, ..Default::default() }).unwrap();
        let when: Vec<&str> = today.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.published.as_str()) } else { None }).take(6).collect();
        eprintln!("today: {when:?}");
        assert!(!when.is_empty() && when.iter().filter(|w| !w.is_empty()).all(|w| w.contains("minute") || w.contains("hour") || w.contains("second") || w.contains("1 day")));
        // YouTube's chips, and one of them picked
        eprintln!("search chips: {:?}", all.chips.iter().map(|c| (&c.label, c.token.is_some())).collect::<Vec<_>>());
        assert!(all.chips.len() > 3 && all.chips[0].token.is_none());
        let c = all.chips.iter().find(|c| c.label == "Recently uploaded").unwrap();
        let recent = super::more("search", c.token.as_deref().unwrap()).unwrap();
        let when: Vec<&str> = recent.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.published.as_str()) } else { None }).take(6).collect();
        eprintln!("recently uploaded: {} items {when:?}, cont {}", recent.items.len(), recent.cont.is_some());
        assert!(recent.items.len() > 5);
        let long = super::search(q, SearchFilter { kind: 1, duration: 2, ..Default::default() }).unwrap();
        let durs: Vec<&str> = long.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.duration.as_str()) } else { None }).take(6).collect();
        eprintln!("over 20 min: {durs:?}");
        assert!(durs.iter().filter(|d| !d.is_empty()).all(|d| d.matches(':').count() == 2 || d.split(':').next().and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| m >= 20)));
        // related chips: picking one loads a different list
        let w = super::watch("dQw4w9WgXcQ", None).unwrap();
        // (YouTube sends these only when you're signed in)
        eprintln!("related chips: {:?}", w.related.chips.iter().map(|c| (&c.label, c.token.is_some())).collect::<Vec<_>>());
        if let Some(c) = w.related.chips.iter().find(|c| c.token.is_some()) {
            let more = super::more("next", c.token.as_deref().unwrap()).unwrap();
            let first = |p: &super::Page| p.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.id.clone()) } else { None }).take(5).collect::<Vec<_>>();
            eprintln!("chip {:?}: {} items, first {:?} vs {:?}", c.label, more.items.len(), first(&more), first(&w.related));
            assert!(more.items.len() > 5 && first(&more) != first(&w.related));
        }
        // its posts, and the next ones
        let posts = super::channel("UCsBjURrPoezykLs9EqgamOA", super::ChannelTab::Posts).unwrap();
        let p = &posts.videos.posts;
        eprintln!("posts: {}, {} with pictures, {} polls, {} videos, first {:?}", p.len(), p.iter().filter(|p| !p.images.is_empty()).count(), p.iter().filter(|p| !p.poll.is_empty()).count(), p.iter().filter(|p| p.video.is_some()).count(), p.first().map(|p| (&p.published, &p.likes, &p.comments)));
        assert!(p.len() > 3 && p.iter().all(|p| !p.author.is_empty() && !p.published.is_empty()));
        let more = super::more("browse", posts.videos.cont.as_deref().unwrap()).unwrap();
        eprintln!("more posts: {}", more.posts.len());
        assert!(!more.posts.is_empty());
        // a channel's banner and links
        let ch = super::channel("UCsBjURrPoezykLs9EqgamOA", super::ChannelTab::Videos).unwrap();
        eprintln!("banner {:?}, links {:?}", ch.banner, ch.links);
        assert!(ch.banner.starts_with("https://") && ch.links.is_some());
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
